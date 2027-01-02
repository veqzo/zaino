//! External-program table: one command plus fixed leading arguments per program.
//!
//! Production defaults resolve executables from `PATH`. Daemon settings
//! (`daemon.toml`) can override an entry through `[programs.<name>]` with
//! `command` and optional `args`.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;
use zaino_harness::{Harness, ProgramPurpose};

/// An external program that the Daemon can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum ExternalProgram {
    /// System `git` used by Store sync and Skill packages.
    Git,
    Rtk,
    RtkInstaller,
}

impl ExternalProgram {
    fn from_settings_key(key: &str) -> Option<Self> {
        match key {
            "git" => Some(Self::Git),
            "rtk" => Some(Self::Rtk),
            "rtk-installer" => Some(Self::RtkInstaller),
            _ => None,
        }
    }
}

/// Command plus fixed leading arguments for one external program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramSpec {
    command: OsString,
    leading_args: Vec<OsString>,
}

impl ProgramSpec {
    pub(crate) fn new(
        command: impl Into<OsString>,
        leading_args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        Self {
            command: command.into(),
            leading_args: leading_args.into_iter().map(Into::into).collect(),
        }
    }

    /// Returns the executable name or path.
    pub(crate) fn command(&self) -> &OsStr {
        &self.command
    }

    /// Returns the fixed arguments placed before each call's explicit arguments.
    pub(crate) fn leading_args(&self) -> &[OsString] {
        &self.leading_args
    }
}

/// Table of resolved external programs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramTable {
    git: ProgramSpec,
    rtk: ProgramSpec,
    rtk_installer: ProgramSpec,
    session: BTreeMap<String, ProgramSpec>,
    pub(crate) triggers: TriggerLimits,
    usage: BTreeMap<String, UsagePollSettings>,
}

impl Default for ProgramTable {
    fn default() -> Self {
        Self {
            git: ProgramSpec::new("git", Vec::<OsString>::new()),
            rtk: ProgramSpec::new("rtk", Vec::<OsString>::new()),
            // https://github.com/rtk-ai/rtk/blob/master/docs/guide/getting-started/installation.md
            rtk_installer: if cfg!(windows) {
                // https://learn.microsoft.com/en-us/windows/package-manager/winget/install
                ProgramSpec::new(
                    "winget",
                    [
                        "install",
                        "rtk-ai.rtk",
                        "--accept-source-agreements",
                        "--accept-package-agreements",
                    ],
                )
            } else {
                ProgramSpec::new("brew", ["install", "rtk-ai/tap/rtk"])
            },
            session: BTreeMap::new(),
            triggers: TriggerLimits::default(),
            usage: BTreeMap::new(),
        }
    }
}

impl ProgramTable {
    pub(crate) fn usage(&self, id: &str) -> Option<&UsagePollSettings> {
        self.usage.get(id)
    }

    pub(crate) fn resolve(&self, harness: Harness, purpose: ProgramPurpose) -> Option<ProgramSpec> {
        let name = harness.program(purpose)?;
        Some(
            self.session
                .get(name.to_str()?)
                .cloned()
                .unwrap_or_else(|| ProgramSpec::new(name, Vec::<OsString>::new())),
        )
    }

    /// Returns the command specification for `program`.
    pub(crate) fn get(&self, program: ExternalProgram) -> &ProgramSpec {
        match program {
            ExternalProgram::Git => &self.git,
            ExternalProgram::Rtk => &self.rtk,
            ExternalProgram::RtkInstaller => &self.rtk_installer,
        }
    }

    fn set(&mut self, program: ExternalProgram, spec: ProgramSpec) {
        match program {
            ExternalProgram::Git => self.git = spec,
            ExternalProgram::Rtk => self.rtk = spec,
            ExternalProgram::RtkInstaller => self.rtk_installer = spec,
        }
    }

    /// Loads the table from `daemon.toml`, keeping defaults for entries without an override.
    ///
    /// Unknown `[programs]` keys and empty commands are rejected so a typo does not
    /// silently fall back to a default program.
    pub(crate) fn from_settings_file(path: &Path) -> Result<Self, ProgramFileError> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ProgramFileError::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let settings: ProgramSettingsFile = toml::from_str(&raw)?;
        let mut table = Self {
            triggers: settings.triggers,
            usage: settings.usage,
            ..Self::default()
        };
        for (key, entry) in settings.programs {
            let program = ExternalProgram::from_settings_key(&key);
            if program.is_none()
                && !zaino_harness::Harness::ALL.into_iter().any(|harness| {
                    [
                        ProgramPurpose::Native,
                        ProgramPurpose::Acp,
                        ProgramPurpose::Usage,
                    ]
                    .into_iter()
                    .any(|purpose| harness.program(purpose).as_deref() == Some(Path::new(&key)))
                })
            {
                return Err(ProgramFileError::UnknownProgram { program: key });
            }
            if entry.command.trim().is_empty() {
                return Err(ProgramFileError::EmptyCommand { program: key });
            }
            if entry.command.contains('\0') {
                return Err(ProgramFileError::NulByte {
                    program: key,
                    field: "command",
                });
            }
            if entry.args.iter().any(|arg| arg.contains('\0')) {
                return Err(ProgramFileError::NulByte {
                    program: key,
                    field: "args",
                });
            }
            let spec = ProgramSpec::new(entry.command, entry.args);
            if let Some(program) = program {
                table.set(program, spec);
            } else {
                table.session.insert(key, spec);
            }
        }
        Ok(table)
    }
}

/// Errors produced while loading external-program overrides from `daemon.toml`.
#[derive(Debug, Error)]
pub(crate) enum ProgramFileError {
    /// Reading `daemon.toml` failed.
    #[error("failed to read `{path}`: {source}")]
    Read {
        /// Settings file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing `daemon.toml` failed.
    #[error("failed to parse TOML: {0}")]
    Parse(#[from] toml::de::Error),
    /// `programs.<name>` is not a known external program.
    #[error("unknown external program `{program}` in `[programs]`")]
    UnknownProgram {
        /// Unknown table key.
        program: String,
    },
    /// `programs.<name>.command` is empty or whitespace-only.
    #[error("`programs.{program}.command` must not be empty")]
    EmptyCommand {
        /// Program table key.
        program: String,
    },
    /// A command or argument contains a NUL byte.
    #[error("`programs.{program}.{field}` must not contain a NUL byte")]
    NulByte {
        /// Program table key.
        program: String,
        /// Field name (`command` or `args`).
        field: &'static str,
    },
}

#[derive(Debug, Deserialize)]
struct ProgramSettingsFile {
    #[serde(default)]
    triggers: TriggerLimits,
    #[serde(default)]
    programs: BTreeMap<String, ProgramSettingsEntry>,
    #[serde(default)]
    usage: BTreeMap<String, UsagePollSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UsagePollSettings {
    pub(crate) base_url: Option<String>,
    pub(crate) poll_interval_seconds: Option<std::num::NonZeroU64>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TriggerLimits {
    max_active_schedules: Option<std::num::NonZeroUsize>,
    max_self_heartbeat_runs: Option<std::num::NonZeroU32>,
}

impl TriggerLimits {
    pub(crate) fn schedules(self) -> usize {
        self.max_active_schedules
            .map_or(10, std::num::NonZeroUsize::get)
    }
    pub(crate) fn self_runs(self) -> u32 {
        self.max_self_heartbeat_runs
            .map_or(1000, std::num::NonZeroU32::get)
    }
}

#[derive(Debug, Deserialize)]
struct ProgramSettingsEntry {
    command: String,
    #[serde(default)]
    args: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_table_resolves_git_from_path_without_leading_args() {
        let table = ProgramTable::default();
        let git = table.get(ExternalProgram::Git);
        assert_eq!(git.command(), OsStr::new("git"));
        let no_args: &[OsString] = &[];
        assert_eq!(git.leading_args(), no_args);
    }

    #[test]
    fn settings_file_overrides_command_and_leading_args() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.toml");
        std::fs::write(
            &path,
            "machine = \"test\"\n\n[programs.git]\ncommand = \"/opt/git-wrapper\"\nargs = [\"--fixed\", \"-c\"]\n",
        )
        .expect("write daemon.toml");

        let table = ProgramTable::from_settings_file(&path).expect("load programs");
        let git = table.get(ExternalProgram::Git);
        assert_eq!(git.command(), OsStr::new("/opt/git-wrapper"));
        assert_eq!(
            git.leading_args(),
            [OsString::from("--fixed"), OsString::from("-c")]
        );
    }

    #[test]
    fn settings_file_rejects_unknown_program_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.toml");
        std::fs::write(&path, "[programs.gti]\ncommand = \"git\"\n").expect("write daemon.toml");

        let err = ProgramTable::from_settings_file(&path).expect_err("unknown key must fail");
        assert!(
            err.to_string().contains("gti"),
            "error must name the unknown key: {err}"
        );
    }
}
