//! Import hooks embedded in native settings or stored in separate named groups.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use zaino_config::{DetectedSecret, HookEvent, HookTool, redact_secret_preview, suggest_var_name};
use zaino_harness::{FilePermissions, Harness, legacy_sync_script_name, reverse_map_hook_tool};

use super::super::{ImportError, ImportReport, OverwriteMode, SecretPrompter, write_store_file};

use super::sanitize_filename_stem;
use super::secrets::prompt_and_replace_secret;

#[derive(Serialize)]
struct HookTomlFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    harnesses: Option<Vec<String>>,
    enabled: bool,
    event: HookEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<HookTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    matcher: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout: Option<u64>,
    command: String,
}

pub(super) fn import_hooks(
    harness: Harness,
    source_path: &Path,
    hooks: Vec<zaino_harness::NativeHook<'_>>,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut counters = std::collections::BTreeMap::new();
    for hook in hooks {
        let Some(event) = harness.import_hook_event(hook.event) else {
            continue;
        };
        let Some(raw) = hook.handler["command"].as_str() else {
            continue;
        };
        let full = if hook.name.is_none() {
            format_command_with_args(raw, hook.handler.get("args"))
        } else {
            raw.to_owned()
        };
        if let Some(script_name) = legacy_sync_script_name(&full) {
            report.skipped_legacy_hooks.push(script_name.to_owned());
            continue;
        }
        let event_stem = hook.event.to_ascii_lowercase();
        let (stem, field) = if let Some((name, suffix)) = hook.name {
            let stem = format!(
                "{}-{}{suffix}",
                sanitize_filename_stem(name),
                sanitize_filename_stem(&event_stem)
            );
            let field = format!("hooks.{stem}.command");
            (stem, field)
        } else {
            let counter = counters.entry(hook.event).or_insert(0usize);
            *counter += 1;
            (
                format!("{harness}-{event_stem}-{counter}"),
                format!("hooks.{}[{counter}].command", hook.event),
            )
        };
        let Some(command) =
            resolve_hook_command(source_path, &field, &stem, &full, prompter, report)?
        else {
            continue;
        };
        let raw_matcher = hook
            .matcher
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "*");
        let (tool, matcher) = classify_imported_matcher(harness, raw_matcher);
        let timeout = hook.handler["timeout"].as_u64().filter(|&t| t > 0);
        let doc = HookTomlFile {
            harnesses: Some(vec![harness.as_str().to_owned()]),
            enabled: true,
            event,
            tool,
            matcher,
            timeout,
            command,
        };
        let target = store_root.join("hooks").join(format!("{stem}.toml"));
        let rendered =
            toml::to_string_pretty(&doc).map_err(|source| ImportError::SerializeToml {
                path: target.clone(),
                source,
            })?;
        write_store_file(
            store_root,
            &target,
            rendered.as_bytes(),
            FilePermissions::UserOnly,
            overwrite,
            report,
        )?;
    }
    Ok(())
}

pub(super) fn import_named_hooks(
    harness: Harness,
    source_path: &Path,
    raw: &str,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed = harness
        .parse_native_guards(raw)
        .map_err(|source| ImportError::ParseJson {
            path: source_path.to_path_buf(),
            source,
        })?;
    import_hooks(
        harness,
        source_path,
        parsed.hooks(),
        store_root,
        overwrite,
        prompter,
        report,
    )
}

fn classify_imported_matcher(
    harness: Harness,
    raw_matcher: Option<&str>,
) -> (Option<HookTool>, Option<String>) {
    let Some(raw) = raw_matcher else {
        return (None, None);
    };
    if let Some(tool) = reverse_map_hook_tool(harness, raw) {
        (Some(tool), None)
    } else {
        (None, Some(raw.to_owned()))
    }
}

fn format_command_with_args(cmd: &str, args: Option<&Value>) -> String {
    let Some(arr) = args.and_then(Value::as_array) else {
        return cmd.to_owned();
    };
    let mut parts = vec![cmd.to_owned()];
    for item in arr {
        if let Some(s) = item.as_str() {
            if s.contains(' ') || s.contains('\t') {
                parts.push(format!("\"{s}\""));
            } else {
                parts.push(s.to_owned());
            }
        }
    }
    parts.join(" ")
}

fn resolve_hook_command(
    source_path: &Path,
    field_path: &str,
    context_prefix: &str,
    raw_cmd: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    let detected =
        super::super::markdown::shell_command_has_secret(raw_cmd).then(|| DetectedSecret {
            suggested_var: suggest_var_name(context_prefix, Some("COMMAND")),
            redacted_preview: redact_secret_preview(raw_cmd.trim()),
        });
    let Some(detected) = detected else {
        return Ok(Some(raw_cmd.to_owned()));
    };
    prompt_and_replace_secret(source_path, field_path, raw_cmd, detected, prompter, report)
}
