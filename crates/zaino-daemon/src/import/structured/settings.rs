//! Import native settings and permission policies.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};
use zaino_config::PolicyMode;
use zaino_harness::{FilePermissions, Harness};

use super::super::markdown::read_optional_utf8;
use super::super::{ImportError, ImportReport, OverwriteMode, SecretPrompter, write_store_file};
use super::hooks::import_hooks;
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

type Section = BTreeMap<String, toml::Value>;

#[derive(Default)]
pub(super) struct SettingsTomlFile {
    original: Option<(toml_edit::DocumentMut, toml::Table)>,
    default_policy: Option<String>,
    sections: BTreeMap<&'static str, Section>,
}

impl SettingsTomlFile {
    pub(super) fn section(&mut self, harness: Harness) -> &mut Section {
        self.sections.entry(harness.as_str()).or_default()
    }
}

impl Serialize for SettingsTomlFile {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        if let Some(policy) = &self.default_policy {
            map.serialize_entry("default_policy", policy)?;
        }
        // Harness order preserves the original Store bytes and approval IDs.
        for id in Harness::ALL.map(Harness::as_str) {
            if let Some(section) = self.sections.get(id).filter(|s| !s.is_empty()) {
                map.serialize_entry(id, section)?;
            }
        }
        map.end()
    }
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
    let parsed = harness
        .parse_native_guards(raw)
        .map_err(|source| ImportError::ParseJson {
            path: source_path.to_path_buf(),
            source,
        })?;
    let root_obj = parsed.settings();

    if let Some(perm_val) = root_obj.get("permissions") {
        if let Some(perm_obj) = perm_val.as_object() {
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
        } else if let Some(perm_arr) = perm_val.as_array() {
            import_permissions_array(
                harness,
                source_path,
                perm_arr,
                store_root,
                settings_file,
                overwrite,
                prompter,
                report,
            )?;
        }
    }

    if let Some(mcp_obj) = root_obj
        .get(harness.mcp_section())
        .and_then(Value::as_object)
        && mcp_obj.contains_key("servers")
    {
        for key in mcp_obj.keys() {
            if key != "servers" {
                report.warnings.push(format!(
                    "MCP sibling key `{}.{key}` in {} is not stored by Zaino",
                    harness.mcp_section(),
                    source_path.display()
                ));
            }
        }
    }

    import_hooks(
        harness,
        source_path,
        parsed.hooks(),
        store_root,
        overwrite,
        prompter,
        report,
    )?;

    let secret_prefix = harness.as_str().to_ascii_uppercase();
    for (key, val) in root_obj {
        if key == "permissions" || key == harness.mcp_section() {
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
                    let mut tbl = match (overwrite, settings_file.section(harness).get("env")) {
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
                        .section(harness)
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
                settings_file.section(harness).insert(key.clone(), toml_val);
            } else {
                settings_file
                    .section(harness)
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

#[expect(
    clippy::too_many_arguments,
    reason = "shares source and import state with structured import"
)]
fn import_permissions_array(
    harness: Harness,
    source_path: &Path,
    perm_arr: &[Value],
    store_root: &Path,
    settings_file: &mut SettingsTomlFile,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut allow_raw = Vec::new();
    let mut ask_raw = Vec::new();
    let mut deny_raw = Vec::new();
    let mut strongest_seen: u8 = 0;
    let mut warned_order = false;
    for entry in perm_arr {
        let Some(action) = entry.get("action").and_then(Value::as_str) else {
            report.warnings.push(format!(
                "skipping unrecognized permission entry in {}",
                source_path.display()
            ));
            continue;
        };
        let Some(resource) = entry.get("resource").and_then(Value::as_str) else {
            report.warnings.push(format!(
                "skipping permission entry for `{action}` without string resource in {}",
                source_path.display()
            ));
            continue;
        };
        let Some(effect) = entry.get("effect").and_then(Value::as_str) else {
            report.warnings.push(format!(
                "skipping permission entry for `{action}` without string effect in {}",
                source_path.display()
            ));
            continue;
        };
        if action != "shell" {
            report.warnings.push(format!(
                "skipping unsupported permission action `{action}` in {}",
                source_path.display()
            ));
            continue;
        }
        let rank = match effect {
            "allow" => 1,
            "ask" => 2,
            "deny" => 3,
            other => {
                report.warnings.push(format!(
                    "skipping permission entry with unknown effect `{other}` in {}",
                    source_path.display()
                ));
                continue;
            }
        };
        if rank < strongest_seen && !warned_order {
            report.warnings.push(format!(
                "permissions in {} have a weaker rule after a stricter rule; last-match order is not preserved by Zaino (imported policy orders allow, ask, deny and is stricter)",
                source_path.display()
            ));
            warned_order = true;
        }
        strongest_seen = strongest_seen.max(rank);
        let store_rule = if resource == "*" {
            "Bash".to_owned()
        } else if let Some(prefix) = resource.strip_suffix(" *") {
            format!("Bash({prefix}:*)")
        } else {
            format!("Bash({resource})")
        };
        match effect {
            "allow" => allow_raw.push(Value::String(store_rule)),
            "ask" => ask_raw.push(Value::String(store_rule)),
            "deny" => deny_raw.push(Value::String(store_rule)),
            _ => {}
        }
    }
    if allow_raw.is_empty() && ask_raw.is_empty() && deny_raw.is_empty() {
        return Ok(());
    }
    let allow = resolve_string_list(
        source_path,
        "permissions.allow",
        (!allow_raw.is_empty()).then_some(&Value::Array(allow_raw)),
        prompter,
        report,
    )?;
    let ask = resolve_string_list(
        source_path,
        "permissions.ask",
        (!ask_raw.is_empty()).then_some(&Value::Array(ask_raw)),
        prompter,
        report,
    )?;
    let deny = resolve_string_list(
        source_path,
        "permissions.deny",
        (!deny_raw.is_empty()).then_some(&Value::Array(deny_raw)),
        prompter,
        report,
    )?;
    let policy_doc = PolicyTomlFile {
        name: "Imported Policy".to_owned(),
        description: format!(
            "Imported from {} native permissions.",
            harness.display_name()
        ),
        mode: PolicyMode::Default,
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
                settings_file.section(harness).insert(key.clone(), toml_val);
            } else {
                settings_file
                    .section(harness)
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
    let parse_error = |source| ImportError::ParseToml {
        path: target.clone(),
        source,
    };
    let mut tables: toml::Table = toml::from_str(&raw).map_err(parse_error)?;
    let original = if tables
        .keys()
        .any(|key| !import_keys().any(|owned| owned == key))
        || raw.contains('#')
    {
        Some((parse_document(&target, &raw)?, tables.clone()))
    } else {
        None
    };
    let mut settings = SettingsTomlFile {
        original,
        default_policy: tables
            .remove("default_policy")
            .map(toml::Value::try_into)
            .transpose()
            .map_err(parse_error)?,
        ..SettingsTomlFile::default()
    };
    for id in Harness::ALL.map(Harness::as_str) {
        if let Some(table) = tables.remove(id) {
            settings
                .sections
                .insert(id, table.try_into().map_err(parse_error)?);
        }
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
        && settings_file.sections.values().all(Section::is_empty)
    {
        return Ok(());
    }
    let target = store_root.join("settings.toml");
    let mut rendered =
        toml::to_string_pretty(settings_file).map_err(|source| ImportError::SerializeToml {
            path: target.clone(),
            source,
        })?;
    // Replacing an unchanged table would discard its comments and formatting.
    if let Some((mut document, before)) = settings_file.original.clone() {
        let mut imported = parse_document(&target, &rendered)?;
        let after: toml::Table =
            toml::from_str(&rendered).map_err(|source| ImportError::ParseToml {
                path: target.clone(),
                source,
            })?;
        for key in import_keys() {
            if before.get(key) == after.get(key) {
                continue;
            }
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
