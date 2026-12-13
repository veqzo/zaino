//! Shared hook command expansion, legacy sync filtering, and shell/PowerShell formatting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use zaino_config::{
    ExpansionMode, HookCommand, HookEntry, SecretError, SecretMap, scan_var_names, sha256_hex,
};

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
        HookCommand::Inline(cmd) => crate::import::is_legacy_sync_command_text(cmd),
    }
}

pub(crate) fn is_legacy_sync_script_name(name: &str) -> bool {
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
    pub(crate) template: ExpandedHookCommand,
    pub(crate) inline_substituted_vars: Vec<String>,
    pub(crate) script_hash: Option<String>,
}

/// One version of the script tree, including sibling files imported by hooks.
#[derive(Clone, PartialEq, Eq)]
pub struct HookScriptSnapshot {
    root: PathBuf,
    files: BTreeMap<String, (String, Vec<u8>)>,
    approved: bool,
}

impl std::fmt::Debug for HookScriptSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HookScriptSnapshot")
            .field("root", &self.root)
            .field("file_count", &self.files.len())
            .field("approved", &self.approved)
            .finish()
    }
}

impl HookScriptSnapshot {
    fn read(
        ctx: &GenerationContext<'_>,
        destination: &Path,
    ) -> Result<Self, HarnessGenerationError> {
        let source_root = ctx.store_root.as_path().join("hooks").join("scripts");
        let files = ctx
            .store
            .structured
            .hook_scripts
            .iter()
            .map(|name| {
                let bytes = read_script(&source_root.join(script_relative_path(name)))?;
                Ok((name.clone(), (sha256_hex(&bytes), bytes)))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let hashes: Vec<_> = files.iter().map(|(name, (hash, _))| (name, hash)).collect();
        let tree_hash = sha256_hex(serde_json::json!(hashes).to_string().as_bytes());
        Ok(Self {
            root: destination.join(tree_hash),
            files,
            approved: false,
        })
    }

    /// Returns exact bytes to install before committing any generated native hook.
    pub fn into_approved_files(self) -> impl Iterator<Item = (PathBuf, Vec<u8>)> {
        self.files
            .into_iter()
            .filter(move |_| self.approved)
            .map(move |(name, (_, bytes))| (self.root.join(script_relative_path(&name)), bytes))
    }
}

fn read_script(path: &Path) -> Result<Vec<u8>, HarnessGenerationError> {
    std::fs::read(path).map_err(|source| HarnessGenerationError::ReadHookScript {
        path: path.to_path_buf(),
        source,
    })
}

fn script_relative_path(name: &str) -> PathBuf {
    name.split('/').collect()
}

pub(crate) fn retain_approved_script(plan: &mut GenerationPlan, hash: Option<&str>) {
    if let Some(tree) = plan.hook_scripts.as_mut().filter(|_| hash.is_some()) {
        tree.approved = true;
    }
}

pub(crate) fn expand_hook_command(
    hook: &HookEntry,
    harness: Harness,
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> Result<ExpandedHookResult, HarnessGenerationError> {
    let mut inline_substituted_vars = Vec::new();
    let mut script_hash = None;

    let (command, template) = match &hook.command {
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
            (
                ExpandedHookCommand::Inline(expanded),
                ExpandedHookCommand::Inline(with_harness),
            )
        }
        HookCommand::Script(spec) => {
            if !ctx.store.structured.hook_scripts.contains(&spec.script) {
                return Err(HarnessGenerationError::MissingHookScript {
                    store_path: hook.store_path.clone(),
                    script: spec.script.clone(),
                });
            }

            let script_path =
                if let Some(destination) = ctx.hook_script_dir {
                    if plan.hook_scripts.is_none() {
                        plan.hook_scripts = Some(HookScriptSnapshot::read(ctx, destination)?);
                    }
                    let Some((tree, hash)) = plan.hook_scripts.as_ref().and_then(|tree| {
                        tree.files.get(&spec.script).map(|(hash, _)| (tree, hash))
                    }) else {
                        return Err(HarnessGenerationError::MissingHookScript {
                            store_path: hook.store_path.clone(),
                            script: spec.script.clone(),
                        });
                    };
                    script_hash = Some(hash.clone());
                    tree.root.join(script_relative_path(&spec.script))
                } else {
                    let path = ctx
                        .store_root
                        .as_path()
                        .join("hooks")
                        .join("scripts")
                        .join(script_relative_path(&spec.script));
                    script_hash = Some(sha256_hex(&read_script(&path)?));
                    path
                };
            let script_str = script_path.to_string_lossy().into_owned();

            let (command, prefix_args) = if let Some(runtime) = &spec.runtime {
                (runtime.clone(), &[][..])
            } else {
                let Some((interpreter, prefix_args)) = default_script_interpreter(&spec.script)
                else {
                    return Err(HarnessGenerationError::UnsupportedHookScriptExtension {
                        store_path: hook.store_path.clone(),
                        script: spec.script.clone(),
                    });
                };
                (interpreter.to_owned(), prefix_args)
            };
            let args: Vec<_> = spec
                .args
                .iter()
                .map(|arg| arg.replace("{harness}", harness.as_str()))
                .collect();
            let mut expand = |text: &str| {
                expand_collecting(
                    text,
                    ctx.secrets,
                    ExpansionMode::Substitute,
                    missing,
                    substituted,
                )
            };
            // The script path is derived locally. Only Store template strings undergo expansion.
            let render_args = |args: Vec<String>| {
                prefix_args
                    .iter()
                    .copied()
                    .map(str::to_owned)
                    .chain(std::iter::once(script_str.clone()))
                    .chain(args)
                    .collect()
            };
            (
                ExpandedHookCommand::Script {
                    command: expand(&command),
                    args: render_args(args.iter().map(|arg| expand(arg)).collect()),
                },
                ExpandedHookCommand::Script {
                    command,
                    args: render_args(args),
                },
            )
        }
    };

    Ok(ExpandedHookResult {
        command,
        template,
        inline_substituted_vars,
        script_hash,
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
