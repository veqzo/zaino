//! Machine-local settings persistence and Machine identity resolution.

use std::io::ErrorKind;
use std::path::PathBuf;

use thiserror::Error;
use zaino_config::{
    LocalSettings, LocalSettingsError, MachineName, MachineNameError, MachineSource,
    ResolvedMachine,
};

use crate::paths::{DaemonPaths, ENV_MACHINE, create_private_dir_all};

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
    let serialized = settings.to_toml_string()?;
    std::fs::write(&path, serialized)
        .map_err(|err| MachineIdentityError::WriteSettings { path, source: err })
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
