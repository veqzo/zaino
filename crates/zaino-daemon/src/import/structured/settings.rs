//! Import native settings and permission policies.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zaino_config::PolicyMode;
use zaino_harness::{FilePermissions, Harness};

use super::super::markdown::read_optional_utf8;
use super::super::{ImportError, ImportReport, OverwriteMode, SecretPrompter, write_store_file};
use super::hooks::import_embedded_hooks;
use super::parse_json_config;
use super::secrets::{resolve_secret_string_map, resolve_string_list, sanitize_json_to_toml};

#[derive(Serialize)]
struct PolicyTomlFile {
    name: String,
    description: String,
    mode: PolicyMode,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    allow: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ask: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deny: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct SettingsTomlFile {
    #[serde(skip)]
    original: Option<toml_edit::DocumentMut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_policy: Option<String>,
    #[serde(default, rename = "claude", skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) settings_with_guards: BTreeMap<String, toml::Value>,
    #[serde(default, rename = "agy", skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) standalone_settings: BTreeMap<String, toml::Value>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "shares source and import state with structured import"
)]
pub(super) fn import_settings_with_guards(
    harness: Harness,
    source_path: &Path,
    raw: &str,
    store_root: &Path,
    settings_file: &mut SettingsTomlFile,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed = parse_json_config(source_path, raw)?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(());
    };

    if let Some(perm_obj) = root_obj.get("permissions").and_then(Value::as_object) {
        import_permissions(
            harness,
            source_path,
            perm_obj,
            store_root,
            settings_file,
            overwrite,
            prompter,
            report,
        )?;
    }

    if let Some(hooks_obj) = root_obj.get("hooks").and_then(Value::as_object) {
        import_embedded_hooks(
            harness,
            source_path,
            hooks_obj,
            store_root,
            overwrite,
            prompter,
            report,
        )?;
    }

    let secret_prefix = harness.as_str().to_ascii_uppercase();
    for (key, val) in root_obj {
        if key == "permissions" || key == "hooks" {
            continue;
        }
        if key == "env" {
            if let Some(env_obj) = val.as_object() {
                let resolved_env = resolve_secret_string_map(
                    source_path,
                    &format!("{harness}.env"),
                    &secret_prefix,
                    Some(env_obj),
                    prompter,
                    report,
                )?;
                if !resolved_env.is_empty() {
                    let mut tbl = match (overwrite, settings_file.settings_with_guards.get("env")) {
                        (OverwriteMode::SkipConflicts, Some(toml::Value::Table(existing))) => {
                            existing.clone()
                        }
                        _ => toml::map::Map::new(),
                    };
                    for (ek, ev) in resolved_env {
                        if overwrite == OverwriteMode::Overwrite {
                            tbl.insert(ek, toml::Value::String(ev));
                        } else {
                            tbl.entry(ek).or_insert(toml::Value::String(ev));
                        }
                    }
                    settings_file
                        .settings_with_guards
                        .insert("env".to_owned(), toml::Value::Table(tbl));
                }
            }
            continue;
        }

        if let Some(toml_val) = sanitize_json_to_toml(
            source_path,
            &format!("{harness}.{key}"),
            &secret_prefix,
            Some(key),
            val,
            prompter,
            report,
        )? {
            if overwrite == OverwriteMode::Overwrite {
                settings_file
                    .settings_with_guards
                    .insert(key.clone(), toml_val);
            } else {
                settings_file
                    .settings_with_guards
                    .entry(key.clone())
                    .or_insert(toml_val);
            }
        }
    }

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "shares source and import state with structured import"
)]
fn import_permissions(
    harness: Harness,
    source_path: &Path,
    perm_obj: &Map<String, Value>,
    store_root: &Path,
    settings_file: &mut SettingsTomlFile,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mode = match perm_obj.get("defaultMode").and_then(Value::as_str) {
        Some(raw) => harness.import_policy_mode(raw).unwrap_or_else(|| {
            report.warnings.push(format!(
                "unknown permissions.defaultMode `{raw}` in {}; using `default`",
                source_path.display()
            ));
            PolicyMode::Default
        }),
        None => PolicyMode::Default,
    };

    let allow = resolve_string_list(
        source_path,
        "permissions.allow",
        perm_obj.get("allow"),
        prompter,
        report,
    )?;
    let ask = resolve_string_list(
        source_path,
        "permissions.ask",
        perm_obj.get("ask"),
        prompter,
        report,
    )?;
    let deny = resolve_string_list(
        source_path,
        "permissions.deny",
        perm_obj.get("deny"),
        prompter,
        report,
    )?;

    let policy_doc = PolicyTomlFile {
        name: "Imported Policy".to_owned(),
        description: format!(
            "Imported from {} native permissions.",
            harness.display_name()
        ),
        mode,
        allow,
        ask,
        deny,
    };
    let target = store_root.join("policies").join("imported.toml");
    let rendered =
        toml::to_string_pretty(&policy_doc).map_err(|source| ImportError::SerializeToml {
            path: target.clone(),
            source,
        })?;
    write_store_file(
        store_root,
        &target,
        rendered.as_bytes(),
        FilePermissions::Default,
        overwrite,
        report,
    )?;
    if settings_file.default_policy.is_none() {
        settings_file.default_policy = Some("imported".to_owned());
    }
    Ok(())
}

pub(super) fn import_standalone_settings(
    harness: Harness,
    source_path: &Path,
    raw: &str,
    settings_file: &mut SettingsTomlFile,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed = parse_json_config(source_path, raw)?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(());
    };
    let secret_prefix = harness.as_str().to_ascii_uppercase();
    for (key, val) in root_obj {
        if let Some(toml_val) = sanitize_json_to_toml(
            source_path,
            &format!("{harness}.{key}"),
            &secret_prefix,
            Some(key),
            val,
            prompter,
            report,
        )? {
            if overwrite == OverwriteMode::Overwrite {
                settings_file
                    .standalone_settings
                    .insert(key.clone(), toml_val);
            } else {
                settings_file
                    .standalone_settings
                    .entry(key.clone())
                    .or_insert(toml_val);
            }
        }
    }
    Ok(())
}

pub(super) fn load_existing_settings(store_root: &Path) -> Result<SettingsTomlFile, ImportError> {
    let target = store_root.join("settings.toml");
    let Some(raw) = read_optional_utf8(&target)? else {
        return Ok(SettingsTomlFile::default());
    };
    let mut settings: SettingsTomlFile =
        toml::from_str(&raw).map_err(|source| ImportError::ParseToml {
            path: target.clone(),
            source,
        })?;
    let document = parse_document(&target, &raw)?;
    if document
        .iter()
        .any(|(key, _)| !import_keys().any(|owned| owned == key))
    {
        settings.original = Some(document);
    }
    Ok(settings)
}

fn import_keys() -> impl Iterator<Item = &'static str> {
    std::iter::once("default_policy").chain(Harness::ALL.map(Harness::as_str))
}

fn parse_document(target: &Path, raw: &str) -> Result<toml_edit::DocumentMut, ImportError> {
    raw.parse()
        .map_err(|error: toml_edit::TomlError| ImportError::ParseToml {
            path: target.to_owned(),
            source: serde::de::Error::custom(error),
        })
}

pub(super) fn write_settings_if_nonempty(
    store_root: &Path,
    settings_file: &SettingsTomlFile,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    if settings_file.default_policy.is_none()
        && settings_file.settings_with_guards.is_empty()
        && settings_file.standalone_settings.is_empty()
    {
        return Ok(());
    }
    let target = store_root.join("settings.toml");
    let mut rendered =
        toml::to_string_pretty(settings_file).map_err(|source| ImportError::SerializeToml {
            path: target.clone(),
            source,
        })?;
    // Keep Phase 1 output identical unless the file contains foreign keys.
    if let Some(mut document) = settings_file.original.clone() {
        let mut imported = parse_document(&target, &rendered)?;
        for key in import_keys() {
            if let Some(item) = imported.remove(key) {
                document.insert(key, item);
            } else {
                document.remove(key);
            }
        }
        rendered = document.to_string();
    }
    write_store_file(
        store_root,
        &target,
        rendered.as_bytes(),
        FilePermissions::UserOnly,
        OverwriteMode::Overwrite,
        report,
    )
}
