//! Machine identity and local settings schemas.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Validated Machine identifier (ASCII letters, digits, `-`, `_`, `.`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MachineName(String);

impl MachineName {
    /// Validates and constructs a trimmed [`MachineName`].
    pub fn new(raw: &str) -> Result<Self, MachineNameError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MachineNameError::Empty);
        }
        if trimmed == "." || trimmed == ".." {
            return Err(MachineNameError::Invalid {
                value: trimmed.to_owned(),
            });
        }
        if !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(MachineNameError::Invalid {
                value: trimmed.to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the validated Machine name slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for MachineName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for MachineName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<&str> for MachineName {
    type Error = MachineNameError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for MachineName {
    type Error = MachineNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<MachineName> for String {
    fn from(value: MachineName) -> Self {
        value.0
    }
}

/// Errors produced when validating a [`MachineName`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MachineNameError {
    /// The input was empty or whitespace-only.
    #[error("machine name cannot be empty")]
    Empty,
    /// The input contained disallowed characters or path segments.
    #[error(
        "invalid machine name `{value}`: use ASCII letters, digits, `-`, `_`, or `.` (not `.` or `..`)"
    )]
    Invalid {
        /// The rejected Machine name after trimming.
        value: String,
    },
}

/// Errors produced when validating a Store git remote URL.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RemoteUrlError {
    /// The remote string was empty or whitespace-only.
    #[error("remote URL cannot be empty")]
    Empty,
    /// The remote string contained internal whitespace or control characters.
    #[error("invalid remote URL `{value}`: must not contain whitespace or control characters")]
    Invalid {
        /// The rejected remote string after trimming.
        value: String,
    },
    /// The remote used the unauthenticated `git://` protocol.
    #[error("insecure remote URL: `git://` is not allowed; use `https://` or `ssh://`")]
    GitProtocol,
    /// The remote URL embedded credentials (`user:pass@` or HTTP(S) userinfo).
    #[error(
        "remote URL must not contain embedded credentials; configure a git credential helper instead"
    )]
    EmbeddedCredentials,
}

/// Validates and trims a Store git remote URL or path.
pub fn validate_remote_url(raw: &str) -> Result<String, RemoteUrlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RemoteUrlError::Empty);
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(RemoteUrlError::Invalid {
            value: trimmed.to_owned(),
        });
    }
    if trimmed.to_ascii_lowercase().starts_with("git://") {
        return Err(RemoteUrlError::GitProtocol);
    }
    if crate::packages::has_embedded_repo_credentials(trimmed) {
        return Err(RemoteUrlError::EmbeddedCredentials);
    }
    Ok(trimmed.to_owned())
}

/// Origin from which the active Machine identity was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineSource {
    /// Overridden by the `ZAINO_MACHINE` environment variable.
    Env,
    /// Loaded from persisted Daemon local settings outside `~/.zaino`.
    LocalSettings,
}

/// Resolved Machine identity and its precedence source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMachine {
    /// Validated Machine name.
    pub name: MachineName,
    /// Where the Machine name came from.
    pub source: MachineSource,
}

/// Machine-local Daemon settings stored outside `~/.zaino`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSettings {
    /// Configured name for this Machine.
    pub machine: MachineName,
    /// Optional git remote URL for Store synchronization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Optional Machine-local Role used by `generate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl LocalSettings {
    /// Parses and validates [`LocalSettings`] from TOML text.
    pub fn from_toml_str(input: &str) -> Result<Self, LocalSettingsError> {
        let mut settings: Self =
            toml::from_str(input).map_err(|err| LocalSettingsError::Deserialize(Box::new(err)))?;
        if let Some(remote) = &settings.remote {
            settings.remote = Some(validate_remote_url(remote)?);
        }
        settings.role = settings
            .role
            .map(|role| role.trim().to_owned())
            .filter(|role| !role.is_empty());
        Ok(settings)
    }

    /// Serializes [`LocalSettings`] into pretty TOML text.
    pub fn to_toml_string(&self) -> Result<String, LocalSettingsError> {
        Ok(toml::to_string_pretty(self)?)
    }
}

/// Errors produced when reading or writing [`LocalSettings`] TOML.
#[derive(Debug, Error)]
pub enum LocalSettingsError {
    /// TOML parsing or field validation failed.
    #[error("failed to parse local settings TOML: {0}")]
    Deserialize(#[source] Box<toml::de::Error>),
    /// TOML serialization failed.
    #[error("failed to serialize local settings TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// The `remote` field failed validation.
    #[error(transparent)]
    InvalidRemote(#[from] RemoteUrlError),
}
