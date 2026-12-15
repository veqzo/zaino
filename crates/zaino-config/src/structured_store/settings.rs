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
    /// Native settings with separate policy and hook ownership.
    pub settings_with_guards: BTreeMap<String, Value>,
    /// Native settings without embedded guards.
    pub standalone_settings: BTreeMap<String, Value>,
}

/// Parsed `~/.zaino/settings.toml` configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreSettings {
    /// Active `default_policy` name (for example `"standard-dev"`).
    pub default_policy: Option<String>,
    /// Native settings with separate policy and hook ownership.
    pub settings_with_guards: BTreeMap<String, Value>,
    /// Native settings without embedded guards.
    pub standalone_settings: BTreeMap<String, Value>,
    /// Per-Machine overrides keyed by validated Machine name string.
    pub machines: BTreeMap<String, MachineSettingsOverride>,
}

/// Settings resolved for a specific [`MachineName`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedSettings {
    /// Resolved `default_policy` identifier, if configured.
    pub default_policy: Option<String>,
    /// Native settings with separate policy and hook ownership.
    pub settings_with_guards: BTreeMap<String, Value>,
    /// Native settings without embedded guards.
    pub standalone_settings: BTreeMap<String, Value>,
}

impl StoreSettings {
    /// Resolves base settings combined with `[machines.<machine>.*]` overrides.
    pub fn resolve_for_machine(&self, machine: &MachineName) -> ResolvedSettings {
        let machine_override = self.machines.get(machine.as_str());
        let default_policy = machine_override
            .and_then(|ov| ov.default_policy.as_ref())
            .or(self.default_policy.as_ref())
            .cloned();

        let settings_with_guards = merge_settings_section(
            &self.settings_with_guards,
            machine_override.map(|ov| &ov.settings_with_guards),
        );
        let standalone_settings = merge_settings_section(
            &self.standalone_settings,
            machine_override.map(|ov| &ov.standalone_settings),
        );

        ResolvedSettings {
            default_policy,
            settings_with_guards,
            standalone_settings,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStoreSettings {
    default_policy: Option<String>,
    #[serde(default, rename = "claude")]
    settings_with_guards: toml::map::Map<String, toml::Value>,
    #[serde(default, rename = "agy")]
    standalone_settings: toml::map::Map<String, toml::Value>,
    #[serde(default)]
    machines: BTreeMap<String, RawMachineSettingsOverride>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMachineSettingsOverride {
    default_policy: Option<String>,
    #[serde(default, rename = "claude")]
    settings_with_guards: toml::map::Map<String, toml::Value>,
    #[serde(default, rename = "agy")]
    standalone_settings: toml::map::Map<String, toml::Value>,
}

pub(super) fn parse_settings_toml(raw: &str) -> Result<StoreSettings, StructuredStoreError> {
    let parsed: RawStoreSettings = toml::from_str(raw)?;
    let default_policy = normalize_optional_policy(parsed.default_policy)?;
    let settings_with_guards =
        convert_guarded_section(GUARDED_SECTION, parsed.settings_with_guards)?;
    let standalone_settings = convert_toml_table(parsed.standalone_settings)?;

    let mut machines = BTreeMap::new();
    for (machine_key, ov) in parsed.machines {
        let validated = MachineName::new(&machine_key).map_err(|source| {
            StructuredStoreError::InvalidMachineKey {
                machine: machine_key.clone(),
                source,
            }
        })?;
        let machine_policy = normalize_optional_policy(ov.default_policy)?;
        let guarded_section = format!("machines.{}.{GUARDED_SECTION}", validated.as_str());
        let guarded_override = convert_guarded_section(&guarded_section, ov.settings_with_guards)?;
        let standalone_override = convert_toml_table(ov.standalone_settings)?;
        machines.insert(
            validated.as_str().to_owned(),
            MachineSettingsOverride {
                default_policy: machine_policy,
                settings_with_guards: guarded_override,
                standalone_settings: standalone_override,
            },
        );
    }

    Ok(StoreSettings {
        default_policy,
        settings_with_guards,
        standalone_settings,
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

fn merge_settings_section(
    base: &BTreeMap<String, Value>,
    machine_override: Option<&BTreeMap<String, Value>>,
) -> BTreeMap<String, Value> {
    let Some(override_map) = machine_override else {
        return base.clone();
    };
    let mut dst: Map<String, Value> = base.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    merge_json_objects(&mut dst, override_map);
    dst.into_iter().collect()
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
