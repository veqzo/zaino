//! Store settings (`~/.zaino/settings.toml`) and Machine-specific override resolution.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Number, Value};

use crate::MachineName;

use super::StructuredStoreError;

// This section has reserved keys and a typed environment table in the Store format.
const GUARDED_SECTION: &str = "claude";

/// Machine-specific overrides under `[machines.<name>]` in `settings.toml`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MachineSettingsOverride {
    /// Optional Machine-specific override for `default_policy`.
    pub default_policy: Option<String>,
    /// Native settings keyed by Harness ID.
    pub harnesses: BTreeMap<String, BTreeMap<String, Value>>,
}

/// Parsed `~/.zaino/settings.toml` configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreSettings {
    /// Active `default_policy` name (for example `"standard-dev"`).
    pub default_policy: Option<String>,
    /// Native settings keyed by Harness ID.
    pub harnesses: BTreeMap<String, BTreeMap<String, Value>>,
    /// Per-Machine overrides keyed by validated Machine name string.
    pub machines: BTreeMap<String, MachineSettingsOverride>,
}

/// Settings resolved for a specific [`MachineName`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedSettings {
    /// Resolved `default_policy` identifier, if configured.
    pub default_policy: Option<String>,
    /// Native settings keyed by Harness ID.
    pub harnesses: BTreeMap<String, BTreeMap<String, Value>>,
}

impl StoreSettings {
    /// Resolves base settings combined with `[machines.<machine>.*]` overrides.
    pub fn resolve_for_machine(&self, machine: &MachineName) -> ResolvedSettings {
        let machine_override = self.machines.get(machine.as_str());
        let default_policy = machine_override
            .and_then(|ov| ov.default_policy.as_ref())
            .or(self.default_policy.as_ref())
            .cloned();

        let mut harnesses = self.harnesses.clone();
        if let Some(overrides) = machine_override {
            for (id, section) in &overrides.harnesses {
                let base = harnesses.entry(id.clone()).or_default();
                let mut merged = std::mem::take(base).into_iter().collect();
                merge_json_objects(&mut merged, section);
                *base = merged.into_iter().collect();
            }
        }
        ResolvedSettings {
            default_policy,
            harnesses,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawStoreSettings {
    #[serde(default)]
    machines: BTreeMap<String, RawMachineSettingsOverride>,
    #[serde(flatten)]
    base: RawMachineSettingsOverride,
}

#[derive(Debug, Deserialize)]
struct RawMachineSettingsOverride {
    default_policy: Option<String>,
    #[serde(flatten)]
    harnesses: BTreeMap<String, toml::Table>,
}

impl RawMachineSettingsOverride {
    fn validate(
        self,
        ids: &[&str],
        prefix: &str,
    ) -> Result<MachineSettingsOverride, StructuredStoreError> {
        let default_policy = normalize_optional_policy(self.default_policy)?;
        let mut harnesses = BTreeMap::new();
        for (id, table) in self.harnesses {
            if !ids.contains(&id.as_str()) {
                return Err(StructuredStoreError::UnknownSettingsSection(format!(
                    "{prefix}{id}"
                )));
            }
            let section = if id == GUARDED_SECTION {
                convert_guarded_section(&format!("{prefix}{id}"), table)?
            } else {
                convert_toml_table(table)?
            };
            harnesses.insert(id, section);
        }
        Ok(MachineSettingsOverride {
            default_policy,
            harnesses,
        })
    }
}

pub(super) fn parse_settings_toml(
    raw: &str,
    ids: &[&str],
) -> Result<StoreSettings, StructuredStoreError> {
    let parsed: RawStoreSettings = toml::from_str(raw)?;
    let base = parsed.base.validate(ids, "")?;
    let mut machines = BTreeMap::new();
    for (machine_key, ov) in parsed.machines {
        let validated = MachineName::new(&machine_key).map_err(|source| {
            StructuredStoreError::InvalidMachineKey {
                machine: machine_key.clone(),
                source,
            }
        })?;
        let name = validated.as_str();
        machines.insert(
            name.to_owned(),
            ov.validate(ids, &format!("machines.{name}."))?,
        );
    }

    Ok(StoreSettings {
        default_policy: base.default_policy,
        harnesses: base.harnesses,
        machines,
    })
}

fn normalize_optional_policy(raw: Option<String>) -> Result<Option<String>, StructuredStoreError> {
    let Some(policy) = raw else {
        return Ok(None);
    };
    let trimmed = policy.trim();
    if trimmed.is_empty() {
        return Err(StructuredStoreError::EmptyDefaultPolicy);
    }
    Ok(Some(trimmed.to_owned()))
}

fn convert_guarded_section(
    section: &str,
    table: toml::map::Map<String, toml::Value>,
) -> Result<BTreeMap<String, Value>, StructuredStoreError> {
    let converted = convert_toml_table(table)?;
    for reserved in ["permissions", "hooks"] {
        if converted.contains_key(reserved) {
            return Err(StructuredStoreError::ReservedSettingKey {
                section: section.to_owned(),
                key: reserved.to_owned(),
            });
        }
    }
    if let Some(env_val) = converted.get("env") {
        let Some(env_obj) = env_val.as_object() else {
            return Err(StructuredStoreError::InvalidSettingsEnv {
                section: section.to_owned(),
            });
        };
        if !env_obj.values().all(Value::is_string) {
            return Err(StructuredStoreError::InvalidSettingsEnv {
                section: section.to_owned(),
            });
        }
    }
    Ok(converted)
}

fn convert_toml_table(
    table: toml::map::Map<String, toml::Value>,
) -> Result<BTreeMap<String, Value>, StructuredStoreError> {
    let mut out = BTreeMap::new();
    for (k, v) in table {
        let converted = toml_to_json(&k, v)?;
        out.insert(k, converted);
    }
    Ok(out)
}

fn toml_to_json(key: &str, value: toml::Value) -> Result<Value, StructuredStoreError> {
    match value {
        toml::Value::String(text) => Ok(Value::String(text)),
        toml::Value::Integer(num) => Ok(Value::Number(Number::from(num))),
        toml::Value::Float(num) => {
            let Some(json_num) = Number::from_f64(num) else {
                return Err(StructuredStoreError::NonFiniteFloat {
                    key: key.to_owned(),
                });
            };
            Ok(Value::Number(json_num))
        }
        toml::Value::Boolean(flag) => Ok(Value::Bool(flag)),
        toml::Value::Datetime(dt) => Ok(Value::String(dt.to_string())),
        toml::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(toml_to_json(key, item)?);
            }
            Ok(Value::Array(out))
        }
        toml::Value::Table(table) => {
            let mut out = Map::with_capacity(table.len());
            for (k, v) in table {
                let converted = toml_to_json(&k, v)?;
                out.insert(k, converted);
            }
            Ok(Value::Object(out))
        }
    }
}

fn merge_json_objects<'a>(
    dst: &mut Map<String, Value>,
    src: impl IntoIterator<Item = (&'a String, &'a Value)>,
) {
    for (key, val) in src {
        match (dst.get_mut(key), val) {
            (Some(Value::Object(dst_obj)), Value::Object(src_obj)) => {
                merge_json_objects(dst_obj, src_obj);
            }
            _ => {
                dst.insert(key.clone(), val.clone());
            }
        }
    }
}
