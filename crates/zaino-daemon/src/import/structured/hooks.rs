//! Hook import for Claude Code `settings.json` and `agy` `hooks.json`.

use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};
use zaino_config::{
    DetectedSecret, HookEvent, HookTool, detect_secret_value, is_only_var_refs, is_secret_key_name,
    redact_secret_preview, suggest_var_name,
};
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

pub(super) fn import_claude_hooks(
    source_path: &Path,
    hooks_obj: &Map<String, Value>,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    for (event_key, groups_val) in hooks_obj {
        let Some(event) = parse_claude_hook_event(event_key) else {
            continue;
        };
        let Some(groups) = groups_val.as_array() else {
            continue;
        };

        let mut counter = 0usize;
        for group_val in groups {
            let Some(group_obj) = group_val.as_object() else {
                continue;
            };
            let raw_matcher = group_obj
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty() && *m != "*");

            let Some(handlers) = group_obj.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for handler_val in handlers {
                let Some(handler_obj) = handler_val.as_object() else {
                    continue;
                };
                let Some(cmd_raw) = handler_obj.get("command").and_then(Value::as_str) else {
                    continue;
                };
                let full_cmd = format_claude_hook_command(cmd_raw, handler_obj.get("args"));
                if let Some(script_name) = legacy_sync_script_name(&full_cmd) {
                    report.skipped_legacy_hooks.push(script_name.to_owned());
                    continue;
                }

                counter += 1;
                let hook_name = format!("claude-{}-{}", event_key.to_ascii_lowercase(), counter);
                let Some(command) = resolve_hook_command(
                    source_path,
                    &format!("hooks.{event_key}[{counter}].command"),
                    &hook_name,
                    &full_cmd,
                    prompter,
                    report,
                )?
                else {
                    continue;
                };

                let (tool, matcher) = classify_imported_matcher(Harness::Claude, raw_matcher);
                let timeout = handler_obj
                    .get("timeout")
                    .and_then(Value::as_u64)
                    .filter(|&t| t > 0);
                let doc = HookTomlFile {
                    harnesses: Some(vec![Harness::Claude.as_str().to_owned()]),
                    enabled: true,
                    event,
                    tool,
                    matcher,
                    timeout,
                    command,
                };
                let target = store_root.join("hooks").join(format!("{hook_name}.toml"));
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
        }
    }
    Ok(())
}

pub(super) fn import_agy_hooks_str(
    source_path: &Path,
    raw: &str,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|source| ImportError::ParseJson {
        path: source_path.to_path_buf(),
        source,
    })?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(());
    };

    for (hook_name, spec_val) in root_obj {
        let Some(spec_obj) = spec_val.as_object() else {
            continue;
        };
        for (event_key, entries_val) in spec_obj {
            let Some(event) = parse_agy_hook_event(event_key) else {
                continue;
            };
            let Some(entries) = entries_val.as_array() else {
                continue;
            };
            for (idx, item) in entries.iter().enumerate() {
                let Some(item_obj) = item.as_object() else {
                    continue;
                };
                let event_stem = sanitize_filename_stem(&event_key.to_ascii_lowercase());
                if let Some(nested_hooks) = item_obj.get("hooks").and_then(Value::as_array) {
                    let raw_matcher = item_obj
                        .get("matcher")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|m| !m.is_empty() && *m != "*");
                    for (h_idx, h_val) in nested_hooks.iter().enumerate() {
                        let stem = if entries.len() == 1 && nested_hooks.len() == 1 {
                            format!("{}-{event_stem}", sanitize_filename_stem(hook_name))
                        } else {
                            format!(
                                "{}-{event_stem}-{}-{}",
                                sanitize_filename_stem(hook_name),
                                idx + 1,
                                h_idx + 1
                            )
                        };
                        write_agy_hook_handler(
                            source_path,
                            store_root,
                            &stem,
                            event,
                            raw_matcher,
                            h_val,
                            overwrite,
                            prompter,
                            report,
                        )?;
                    }
                } else {
                    let stem = if entries.len() == 1 {
                        format!("{}-{event_stem}", sanitize_filename_stem(hook_name))
                    } else {
                        format!(
                            "{}-{event_stem}-{}",
                            sanitize_filename_stem(hook_name),
                            idx + 1
                        )
                    };
                    write_agy_hook_handler(
                        source_path,
                        store_root,
                        &stem,
                        event,
                        None,
                        item,
                        overwrite,
                        prompter,
                        report,
                    )?;
                }
            }
        }
    }

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper passing parsed hook handler fields"
)]
fn write_agy_hook_handler(
    source_path: &Path,
    store_root: &Path,
    stem: &str,
    event: HookEvent,
    raw_matcher: Option<&str>,
    handler_val: &Value,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(handler_obj) = handler_val.as_object() else {
        return Ok(());
    };
    let Some(cmd_raw) = handler_obj.get("command").and_then(Value::as_str) else {
        return Ok(());
    };
    if let Some(script_name) = legacy_sync_script_name(cmd_raw) {
        report.skipped_legacy_hooks.push(script_name.to_owned());
        return Ok(());
    }
    let Some(command) = resolve_hook_command(
        source_path,
        &format!("hooks.{stem}.command"),
        stem,
        cmd_raw,
        prompter,
        report,
    )?
    else {
        return Ok(());
    };
    let (tool, matcher) = classify_imported_matcher(Harness::Agy, raw_matcher);
    let timeout = handler_obj
        .get("timeout")
        .and_then(Value::as_u64)
        .filter(|&t| t > 0);
    let doc = HookTomlFile {
        harnesses: Some(vec![Harness::Agy.as_str().to_owned()]),
        enabled: true,
        event,
        tool,
        matcher,
        timeout,
        command,
    };
    let target = store_root.join("hooks").join(format!("{stem}.toml"));
    let rendered = toml::to_string_pretty(&doc).map_err(|source| ImportError::SerializeToml {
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
    )
}

fn parse_claude_hook_event(raw: &str) -> Option<HookEvent> {
    match raw {
        "SessionStart" => Some(HookEvent::SessionStart),
        "SessionEnd" => Some(HookEvent::SessionEnd),
        "PreToolUse" => Some(HookEvent::PreToolUse),
        "PostToolUse" => Some(HookEvent::PostToolUse),
        _ => None,
    }
}

fn parse_agy_hook_event(raw: &str) -> Option<HookEvent> {
    match raw {
        "SessionStart" => Some(HookEvent::SessionStart),
        "Stop" | "SessionEnd" => Some(HookEvent::SessionEnd),
        "PreToolUse" => Some(HookEvent::PreToolUse),
        "PostToolUse" => Some(HookEvent::PostToolUse),
        _ => None,
    }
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

fn format_claude_hook_command(cmd: &str, args: Option<&Value>) -> String {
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
    let detected = detect_secret_value(context_prefix, Some("COMMAND"), raw_cmd).or_else(|| {
        detect_hook_command_secret(raw_cmd).then(|| DetectedSecret {
            suggested_var: suggest_var_name(context_prefix, Some("COMMAND")),
            redacted_preview: redact_secret_preview(raw_cmd.trim()),
        })
    });
    let Some(detected) = detected else {
        return Ok(Some(raw_cmd.to_owned()));
    };
    prompt_and_replace_secret(source_path, field_path, raw_cmd, detected, prompter, report)
}

fn detect_hook_command_secret(cmd: &str) -> bool {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    for (idx, tok) in tokens.iter().enumerate() {
        let stripped = tok.trim_matches(|ch| ch == '"' || ch == '\'');
        if let Some((name, raw_val)) = stripped.split_once('=') {
            let val_single_quoted = raw_val.starts_with('\'');
            let val = raw_val.trim_matches(|ch| ch == '"' || ch == '\'');
            if !name.is_empty()
                && !val.is_empty()
                && (val_single_quoted || !is_only_var_refs(val))
                && is_secret_key_name(name)
            {
                return true;
            }
        }
        if (*tok == "-u" || *tok == "--user")
            && let Some(next_tok) = tokens.get(idx + 1)
            && has_user_pass_secret(next_tok)
        {
            return true;
        }
        if let Some(creds) = stripped.strip_prefix("--user=")
            && has_user_pass_secret(creds)
        {
            return true;
        }
    }
    has_secret_header_shape(cmd)
}

fn has_user_pass_secret(raw: &str) -> bool {
    let cleaned = raw.trim_matches(|ch| ch == '"' || ch == '\'');
    let Some((_user, pass)) = cleaned.split_once(':') else {
        return false;
    };
    let pass_single_quoted = pass.starts_with('\'');
    let pass = pass.trim_matches(|ch| ch == '"' || ch == '\'');
    !pass.is_empty() && (pass_single_quoted || !is_only_var_refs(pass))
}

fn has_secret_header_shape(cmd: &str) -> bool {
    for (colon_idx, _) in cmd.match_indices(':') {
        let before = &cmd[..colon_idx];
        let after = &cmd[colon_idx + 1..];
        if after.starts_with("//") {
            continue;
        }
        let header_start = before
            .rfind(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
            .map_or(0, |pos| pos + 1);
        let header = &before[header_start..];
        if header.is_empty() {
            continue;
        }
        let preceded_ok = header_start == 0
            || before[..header_start]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_whitespace() || ch == '"' || ch == '\'');
        if !preceded_ok || !is_secret_key_name(header) {
            continue;
        }
        let after_trimmed = after.trim_start();
        let val_end = after_trimmed
            .find(|ch: char| ch == '"' || ch == '\'' || ch.is_whitespace())
            .unwrap_or(after_trimmed.len());
        let val = after_trimmed[..val_end].trim();
        if !val.is_empty() && !is_only_var_refs(val) {
            return true;
        }
    }
    false
}
