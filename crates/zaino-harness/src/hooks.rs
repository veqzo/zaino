//! Shared hook command expansion, legacy sync filtering, and shell/PowerShell formatting.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine as _;
use zaino_config::{ExpansionMode, HookCommand, HookEntry, SecretError, SecretMap, scan_var_names};

use crate::mcp::expand_collecting;
use crate::{
    EntryGenerationError, GenerationContext, GenerationPlan, GenerationWarning, Harness,
    HarnessGenerationError,
};

pub(crate) fn is_legacy_sync_hook(hook: &HookEntry) -> bool {
    match &hook.command {
        HookCommand::Script(spec) => spec
            .script
            .rsplit('/')
            .next()
            .is_some_and(is_legacy_sync_script_name),
        HookCommand::Inline(cmd) => cmd.split_whitespace().any(|token| {
            token
                .trim_matches(['"', '\''])
                .rsplit(['/', '\\'])
                .next()
                .is_some_and(is_legacy_sync_script_name)
        }),
    }
}

fn is_legacy_sync_script_name(name: &str) -> bool {
    name == "sync.sh" || name == "push.sh"
}

fn default_script_interpreter(script: &str) -> Option<(&'static str, &'static [&'static str])> {
    let ext = Path::new(script).extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("sh") {
        Some(("bash", &[]))
    } else if ext.eq_ignore_ascii_case("js")
        || ext.eq_ignore_ascii_case("mjs")
        || ext.eq_ignore_ascii_case("cjs")
    {
        Some(("node", &[]))
    } else if ext.eq_ignore_ascii_case("py") {
        Some(("python", &[]))
    } else if ext.eq_ignore_ascii_case("ps1") {
        Some(("powershell", &["-NoProfile", "-File"]))
    } else {
        None
    }
}

pub(crate) enum ExpandedHookCommand {
    Inline(String),
    Script { command: String, args: Vec<String> },
}

pub(crate) struct ExpandedHookResult {
    pub(crate) command: ExpandedHookCommand,
    pub(crate) inline_substituted_vars: Vec<String>,
}

pub(crate) fn expand_hook_command(
    hook: &HookEntry,
    harness: Harness,
    ctx: &GenerationContext<'_>,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> Result<ExpandedHookResult, HarnessGenerationError> {
    let mut inline_substituted_vars = Vec::new();

    let expanded_command = match &hook.command {
        HookCommand::Inline(raw) => {
            let with_harness = raw.replace("{harness}", harness.as_str());
            inline_substituted_vars = scan_var_names(&with_harness);
            let expanded = expand_collecting(
                &with_harness,
                ctx.secrets,
                ExpansionMode::Substitute,
                missing,
                substituted,
            );
            ExpandedHookCommand::Inline(expanded)
        }
        HookCommand::Script(spec) => {
            if !ctx.store.structured.hook_scripts.contains(&spec.script) {
                return Err(HarnessGenerationError::MissingHookScript {
                    store_path: hook.store_path.clone(),
                    script: spec.script.clone(),
                });
            }

            let script_path = spec.script.split('/').fold(
                ctx.store_root.as_path().join("hooks").join("scripts"),
                |acc, part| acc.join(part),
            );
            let script_str = script_path.to_string_lossy().into_owned();

            let expanded_args: Vec<String> = spec
                .args
                .iter()
                .map(|arg| {
                    let with_harness = arg.replace("{harness}", harness.as_str());
                    expand_collecting(
                        &with_harness,
                        ctx.secrets,
                        ExpansionMode::Substitute,
                        missing,
                        substituted,
                    )
                })
                .collect();

            let (command, args) = if let Some(runtime) = &spec.runtime {
                let expanded_runtime = expand_collecting(
                    runtime,
                    ctx.secrets,
                    ExpansionMode::Substitute,
                    missing,
                    substituted,
                );
                let mut full_args = Vec::with_capacity(1 + expanded_args.len());
                full_args.push(script_str);
                full_args.extend(expanded_args);
                (expanded_runtime, full_args)
            } else {
                let Some((interpreter, prefix_args)) = default_script_interpreter(&spec.script)
                else {
                    return Err(HarnessGenerationError::UnsupportedHookScriptExtension {
                        store_path: hook.store_path.clone(),
                        script: spec.script.clone(),
                    });
                };
                let mut full_args = Vec::with_capacity(prefix_args.len() + 1 + expanded_args.len());
                full_args.extend(prefix_args.iter().copied().map(str::to_owned));
                full_args.push(script_str);
                full_args.extend(expanded_args);
                (interpreter.to_owned(), full_args)
            };

            ExpandedHookCommand::Script { command, args }
        }
    };

    Ok(ExpandedHookResult {
        command: expanded_command,
        inline_substituted_vars,
    })
}

/// Expands a raw hook matcher; `None` when the raw or expanded text is empty.
pub(crate) fn expand_raw_matcher(
    raw: &str,
    secrets: &SecretMap,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let expanded = expand_collecting(
        raw,
        secrets,
        ExpansionMode::Substitute,
        missing,
        substituted,
    );
    (!expanded.is_empty()).then_some(expanded)
}

/// Records a per-entry failure for `hook` when `${VAR}` expansion left names in `missing`.
///
/// Returns `true` when the hook failed and the caller must skip it.
pub(crate) fn record_missing_hook_vars(
    plan: &mut GenerationPlan,
    failed_hooks: &mut BTreeMap<String, String>,
    harness: Harness,
    hook: &HookEntry,
    missing: Vec<String>,
) -> bool {
    if missing.is_empty() {
        return false;
    }
    failed_hooks.insert(hook.name.clone(), hook.store_path.clone());
    plan.entry_errors.push(EntryGenerationError {
        harness,
        store_path: hook.store_path.clone(),
        entry: format!("hooks.{}", hook.name),
        source: SecretError::MissingVars { names: missing },
    });
    true
}

pub(crate) fn push_inline_hook_warnings(
    warnings: &mut Vec<GenerationWarning>,
    harness: Harness,
    hook: &HookEntry,
    var_names: Vec<String>,
) {
    for var_name in var_names {
        warnings.push(GenerationWarning::InlineHookVarSubstitution {
            harness,
            store_path: hook.store_path.clone(),
            hook_name: hook.name.clone(),
            var_name,
        });
    }
}

pub(crate) fn render_posix_shell_call(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|tok| posix_shell_quote(tok))
        .collect::<Vec<_>>()
        .join(" ")
}

fn posix_shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b'@')
        })
    {
        return arg.to_owned();
    }
    let escaped = arg.replace('\'', "'\\''");
    format!("'{escaped}'")
}

pub(crate) fn render_powershell_call(tokens: &[String]) -> String {
    let quoted: Vec<String> = tokens
        .iter()
        .map(|tok| format!("'{}'", tok.replace('\'', "''")))
        .collect();
    format!(
        "& {}; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
        quoted.join(" ")
    )
}

pub(crate) fn wrap_powershell_encoded_command(script: &str) -> String {
    // PowerShell `-EncodedCommand` requires standard Base64 of UTF-16LE bytes without a BOM.
    let mut utf16_le = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_le.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16_le);
    format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}")
}
