//! Machine-local settings persistence and Machine identity resolution.

use std::io::ErrorKind;
use std::path::PathBuf;

use thiserror::Error;
use zaino_config::{
    LocalSettings, LocalSettingsError, MachineName, MachineNameError, MachineSource,
    ResolvedMachine,
};
use zaino_harness::FilePermissions;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::paths::{DaemonPaths, ENV_MACHINE, ENV_ROLE, create_private_dir_all};

/// Errors produced when loading, saving, or resolving Machine identity.
#[derive(Debug, Error)]
pub enum MachineIdentityError {
    /// Neither `ZAINO_MACHINE` nor saved local settings define a Machine name.
    #[error(
        "no Machine name configured; run `zaino-daemon init --machine <name>` or set ZAINO_MACHINE"
    )]
    NotConfigured,
    /// `ZAINO_MACHINE` was set but failed Machine name validation.
    #[error("invalid ZAINO_MACHINE value: {0}")]
    InvalidEnvMachine(#[source] MachineNameError),
    /// `ZAINO_MACHINE` contained non-UTF-8 bytes.
    #[error("ZAINO_MACHINE contains non-UTF-8 characters")]
    NonUnicodeEnvMachine,
    /// `ZAINO_ROLE` contained non-UTF-8 bytes.
    #[error("ZAINO_ROLE contains non-UTF-8 characters")]
    NonUnicodeEnvRole,
    /// Reading persisted local settings failed.
    #[error("failed to read local settings `{path}`: {source}")]
    ReadSettings {
        /// Path to `daemon.toml`.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing persisted local settings failed.
    #[error("failed to parse local settings `{path}`: {source}")]
    ParseSettings {
        /// Path to `daemon.toml`.
        path: PathBuf,
        /// Underlying TOML/validation error.
        #[source]
        source: LocalSettingsError,
    },
    /// Writing persisted local settings failed.
    #[error("failed to write local settings `{path}`: {source}")]
    WriteSettings {
        /// Path to `daemon.toml`.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Serializing local settings failed.
    #[error("failed to serialize local settings: {0}")]
    SerializeSettings(#[from] LocalSettingsError),
}

/// Reads persisted Machine-local settings if present.
pub fn load_local_settings(
    paths: &DaemonPaths,
) -> Result<Option<LocalSettings>, MachineIdentityError> {
    let path = paths.local_settings_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(MachineIdentityError::ReadSettings { path, source: err }),
    };

    let settings = LocalSettings::from_toml_str(&raw)
        .map_err(|err| MachineIdentityError::ParseSettings { path, source: err })?;
    Ok(Some(settings))
}

/// Persists Machine-local settings into the Daemon's OS config directory.
pub fn save_local_settings(
    paths: &DaemonPaths,
    settings: &LocalSettings,
) -> Result<(), MachineIdentityError> {
    let config_dir = paths.config_dir();
    create_private_dir_all(config_dir).map_err(|err| MachineIdentityError::WriteSettings {
        path: config_dir.to_path_buf(),
        source: err,
    })?;

    let path = paths.local_settings_path();
    let serialized = serialize_daemon_settings(&path, settings)?;
    write_bytes_atomic_nofollow(&path, serialized.as_bytes(), FilePermissions::UserOnly)
        .map_err(|err| MachineIdentityError::WriteSettings { path, source: err })
}

/// Serializes Machine settings while preserving independent Daemon settings.
fn serialize_daemon_settings(
    path: &std::path::Path,
    settings: &LocalSettings,
) -> Result<String, MachineIdentityError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(raw) => toml::from_str::<toml::Table>(&raw).ok(),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(source) => {
            return Err(MachineIdentityError::ReadSettings {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let Some(mut existing) = existing else {
        return Ok(settings.to_toml_string()?);
    };
    let mut root = toml::Value::try_from(settings).map_err(LocalSettingsError::Serialize)?;
    if let Some(table) = root.as_table_mut() {
        for key in ["programs", "usage"] {
            if let Some(value) = existing.remove(key) {
                table.insert(key.to_owned(), value);
            }
        }
    }
    Ok(toml::to_string_pretty(&root).map_err(LocalSettingsError::Serialize)?)
}

/// Resolves the active Machine identity, giving `ZAINO_MACHINE` precedence over local settings.
pub fn resolve_machine_identity(
    paths: &DaemonPaths,
    env_machine: Option<&str>,
) -> Result<ResolvedMachine, MachineIdentityError> {
    if let Some(raw) = env_machine {
        let name = MachineName::new(raw).map_err(MachineIdentityError::InvalidEnvMachine)?;
        return Ok(ResolvedMachine {
            name,
            source: MachineSource::Env,
        });
    }

    match load_local_settings(paths)? {
        Some(settings) => Ok(ResolvedMachine {
            name: settings.machine,
            source: MachineSource::LocalSettings,
        }),
        None => Err(MachineIdentityError::NotConfigured),
    }
}

/// Reads the optional `ZAINO_MACHINE` environment override.
pub fn read_env_machine() -> Result<Option<String>, MachineIdentityError> {
    match std::env::var_os(ENV_MACHINE) {
        None => Ok(None),
        Some(val) => val
            .into_string()
            .map(Some)
            .map_err(|_| MachineIdentityError::NonUnicodeEnvMachine),
    }
}

/// Reads the optional `ZAINO_ROLE` environment override.
pub(crate) fn read_env_role() -> Result<Option<String>, MachineIdentityError> {
    match std::env::var_os(ENV_ROLE) {
        None => Ok(None),
        Some(val) => val
            .into_string()
            .map(Some)
            .map_err(|_| MachineIdentityError::NonUnicodeEnvRole),
    }
}

/// Normalizes a Machine Role value: trims it and maps empty or `Default` to unset.
pub(crate) fn normalize_machine_role(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && trimmed != "Default").then(|| trimmed.to_owned())
}

/// Where an active Machine Role value came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RoleSource {
    /// Stored in the Machine-local `daemon.toml`.
    #[default]
    Settings,
    /// Read from the `ZAINO_ROLE` environment variable.
    Env,
    /// Given explicitly for one request (`--role` or `effective.compute`).
    Explicit,
}

impl std::fmt::Display for RoleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Settings => f.write_str("daemon.toml"),
            Self::Env => f.write_str("ZAINO_ROLE"),
            Self::Explicit => f.write_str("--role"),
        }
    }
}

/// An active Machine Role identifier together with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMachineRole {
    /// Role identifier.
    pub id: String,
    /// Origin of the value.
    pub source: RoleSource,
}

/// Resolves the active Machine Role, giving `ZAINO_ROLE` precedence over local settings.
///
/// An empty or `Default` value means unset and suppresses the persisted Role.
pub(crate) fn resolve_machine_role(
    paths: &DaemonPaths,
    env_role: Option<&str>,
) -> Result<Option<ResolvedMachineRole>, MachineIdentityError> {
    if let Some(raw) = env_role {
        return Ok(normalize_machine_role(raw).map(|id| ResolvedMachineRole {
            id,
            source: RoleSource::Env,
        }));
    }

    Ok(load_local_settings(paths)?
        .and_then(|settings| settings.role)
        .and_then(|role| normalize_machine_role(&role))
        .map(|id| ResolvedMachineRole {
            id,
            source: RoleSource::Settings,
        }))
}

/// Machine-local workspace directory preferences persisted outside `~/.zaino`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DaemonPreferences {
    /// Whether Session Progress reads GitHub. Missing means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_github_tickets: Option<bool>,
    #[serde(flatten)]
    foreign: serde_json::Map<String, serde_json::Value>,
    /// Search roots scanned by `directories.suggest` for git repositories.
    #[serde(default)]
    pub search_roots: Vec<String>,
    /// Recently opened workspace directories.
    #[serde(default)]
    pub recent_directories: Vec<String>,
}

/// Loads persisted Machine-local workspace preferences, returning defaults if absent.
pub fn load_preferences(paths: &DaemonPaths) -> Result<DaemonPreferences, MachineIdentityError> {
    let path = paths.preferences_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(DaemonPreferences::default()),
        Err(err) => return Err(MachineIdentityError::ReadSettings { path, source: err }),
    };
    serde_json::from_str(&raw).map_err(|err| MachineIdentityError::ReadSettings {
        path,
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })
}

/// Persists Machine-local workspace preferences into the Daemon OS config directory.
pub fn save_preferences(
    paths: &DaemonPaths,
    prefs: &DaemonPreferences,
) -> Result<(), MachineIdentityError> {
    let config_dir = paths.config_dir();
    create_private_dir_all(config_dir).map_err(|err| MachineIdentityError::WriteSettings {
        path: config_dir.to_path_buf(),
        source: err,
    })?;
    let path = paths.preferences_path();
    let serialized =
        serde_json::to_string_pretty(prefs).map_err(|err| MachineIdentityError::WriteSettings {
            path: path.clone(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
        })?;
    write_bytes_atomic_nofollow(&path, serialized.as_bytes(), FilePermissions::UserOnly)
        .map_err(|err| MachineIdentityError::WriteSettings { path, source: err })
}

#[cfg(test)]
mod tests {
    use zaino_config::MachineName;

    use super::*;
    use crate::paths::{DaemonPaths, PathOverrides};

    #[test]
    fn saving_local_settings_preserves_existing_programs_table() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            store_dir: Some(tmp.path().join("store")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        })
        .expect("resolve paths");
        let path = paths.local_settings_path();
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create config dir");
        std::fs::write(
            &path,
            "machine = \"old\"\n\n[programs.git]\ncommand = \"/opt/git-wrapper\"\nargs = [\"--fixed\"]\n",
        )
        .expect("write daemon.toml");

        save_local_settings(
            &paths,
            &LocalSettings {
                machine: MachineName::new("new").expect("machine"),
                remote: None,
                role: None,
            },
        )
        .expect("save settings");

        let raw = std::fs::read_to_string(&path).expect("read daemon.toml");
        assert!(
            raw.contains("machine = \"new\"") || raw.contains("machine = 'new'"),
            "{raw}"
        );
        assert!(raw.contains("[programs.git]"), "{raw}");
        assert!(raw.contains("command = \"/opt/git-wrapper\""), "{raw}");
        assert!(raw.contains("args = [\"--fixed\"]"), "{raw}");
    }
}
