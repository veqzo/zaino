//! Structured config import (MCP servers, permission policies, hooks, and settings) with secret prompting.

mod hooks;
mod mcp;
mod secrets;
mod settings;

use std::path::Path;

use serde_json::Value;
use zaino_harness::{Harness, ImportLayout, NativeTargetKind};

use self::hooks::import_named_hooks;
use self::mcp::import_all_mcp;
pub(super) use self::mcp::import_mcp_file;
use self::settings::{
    import_settings_with_guards, import_standalone_settings, load_existing_settings,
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
    imports: &[(Harness, ImportLayout)],
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_all_mcp(imports, store_root, overwrite, prompter, report)?;

    let mut settings_file = load_existing_settings(store_root)?;
    for &(harness, ref layout) in imports {
        if let Some(path) = &layout.hooks
            && let Some(raw) = read_optional_utf8(path)?
        {
            import_named_hooks(harness, path, &raw, store_root, overwrite, prompter, report)?;
        }
        let (path, kind) = &layout.settings;
        if let Some(raw) = read_optional_utf8(path)? {
            if matches!(kind, NativeTargetKind::SettingsWithGuards) {
                import_settings_with_guards(
                    harness,
                    path,
                    &raw,
                    store_root,
                    &mut settings_file,
                    overwrite,
                    prompter,
                    report,
                )?;
            } else {
                import_standalone_settings(
                    harness,
                    path,
                    &raw,
                    &mut settings_file,
                    overwrite,
                    prompter,
                    report,
                )?;
            }
        }
    }

    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

pub(super) fn import_settings_with_guards_file(
    harness: Harness,
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    let mut settings_file = load_existing_settings(store_root)?;
    settings_file.settings_with_guards.clear();
    import_settings_with_guards(
        harness,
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

pub(super) fn import_named_hooks_file(
    harness: Harness,
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    import_named_hooks(
        harness,
        source.path,
        raw,
        store_root,
        OverwriteMode::Overwrite,
        prompter,
        report,
    )
}

pub(super) fn import_standalone_settings_file(
    harness: Harness,
    source: ImportSource<'_>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    let mut settings_file = load_existing_settings(store_root)?;
    settings_file.standalone_settings.clear();
    import_standalone_settings(
        harness,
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
