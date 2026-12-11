//! Structured config import (MCP servers, permission policies, hooks, and settings) with secret prompting.

mod hooks;
mod mcp;
mod secrets;
mod settings;

use std::path::Path;

use serde_json::Value;
use zaino_harness::Harness;

use self::hooks::import_agy_hooks_str;
use self::mcp::{import_all_mcp, import_mcp_file};
use self::settings::{
    import_agy_settings_str, import_claude_settings_value, load_existing_settings,
    write_settings_if_nonempty,
};
use super::markdown::read_optional_utf8;
use super::{ImportError, ImportReport, ImportSource, OverwriteMode, SecretPrompter};

/// Parses a native JSON config file. Empty or whitespace-only input has no entries.
pub(super) fn parse_json_config(path: &Path, raw: &str) -> Result<Value, ImportError> {
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(raw).map_err(|source| ImportError::ParseJson {
        path: path.to_path_buf(),
        source,
    })
}

pub(super) fn import_all_structured(
    home_dir: &Path,
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_all_mcp(home_dir, claude, store_root, overwrite, prompter, report)?;

    let mut settings_file = load_existing_settings(store_root)?;
    let claude_settings_path = claude.settings_path();
    if let Some(raw) = read_optional_utf8(&claude_settings_path)? {
        import_claude_settings_value(
            &claude_settings_path,
            &raw,
            store_root,
            &mut settings_file,
            overwrite,
            prompter,
            report,
        )?;
    }

    let agy_hooks_path = home_dir.join(".gemini").join("config").join("hooks.json");
    if let Some(raw) = read_optional_utf8(&agy_hooks_path)? {
        import_agy_hooks_str(
            &agy_hooks_path,
            &raw,
            store_root,
            overwrite,
            prompter,
            report,
        )?;
    }

    let agy_config_path = home_dir.join(".gemini").join("config").join("config.json");
    if let Some(raw) = read_optional_utf8(&agy_config_path)? {
        import_agy_settings_str(
            &agy_config_path,
            &raw,
            &mut settings_file,
            overwrite,
            prompter,
            report,
        )?;
    }

    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

pub(super) fn import_claude_mcp_file(
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_mcp_file(source, store_root, Harness::Claude, prompter, report)
}

pub(super) fn import_agy_mcp_file(
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_mcp_file(source, store_root, Harness::Agy, prompter, report)
}

pub(super) fn import_claude_settings_file(
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    let mut settings_file = load_existing_settings(store_root)?;
    settings_file.claude.clear();
    import_claude_settings_value(
        source.path,
        raw,
        store_root,
        &mut settings_file,
        OverwriteMode::Overwrite,
        prompter,
        report,
    )?;
    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

pub(super) fn import_agy_hooks_file(
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    import_agy_hooks_str(
        source.path,
        raw,
        store_root,
        OverwriteMode::Overwrite,
        prompter,
        report,
    )
}

pub(super) fn import_agy_settings_file(
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    let mut settings_file = load_existing_settings(store_root)?;
    settings_file.agy.clear();
    import_agy_settings_str(
        source.path,
        raw,
        &mut settings_file,
        OverwriteMode::Overwrite,
        prompter,
        report,
    )?;
    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "imported".to_owned()
    } else {
        trimmed.to_owned()
    }
}
