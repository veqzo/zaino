//! External editor launch for "Open in editor" (`DESIGN.md` §12.1).
//!
//! Programs come from the user's configured editor (`$VISUAL` / `$EDITOR` in Phase 1). Arguments
//! are passed directly, never through a shell. A `{path}` placeholder in the argument template
//! is replaced; otherwise the file path is appended.

use std::path::Path;
use std::process::Command;

use thiserror::Error;

/// Error opening a file in the configured external editor.
#[derive(Debug, Error)]
pub enum EditorError {
    /// No editor program was configured.
    #[error("no external editor configured; set VISUAL or EDITOR")]
    NotConfigured,
    /// Editor command line was empty.
    #[error("external editor command is empty")]
    EmptyCommand,
    /// Starting the editor process failed.
    #[error("failed to open `{path}` in `{program}`: {source}")]
    Spawn {
        /// Editor program.
        program: String,
        /// File path being opened.
        path: String,
        /// Underlying OS spawn error.
        #[source]
        source: std::io::Error,
    },
}

/// Resolved external editor command and argument template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorLauncher {
    program: String,
    args: Vec<String>,
}

impl EditorLauncher {
    /// Parses a configured editor command line such as `code --wait` or `code --goto {path}`.
    pub fn parse(command_line: &str) -> Result<Self, EditorError> {
        let mut parts = command_line.split_whitespace();
        let Some(program) = parts.next() else {
            return Err(EditorError::EmptyCommand);
        };
        Ok(Self {
            program: program.to_owned(),
            args: parts.map(str::to_owned).collect(),
        })
    }

    /// Resolves the configured editor from `$VISUAL`, then `$EDITOR`.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let command_line = std::env::var("VISUAL")
            .ok()
            .or_else(|| std::env::var("EDITOR").ok())?;
        Self::parse(&command_line).ok()
    }

    /// Editor program name.
    #[must_use]
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Builds the command that opens `path`.
    #[must_use]
    pub fn command_for(&self, path: &Path) -> Command {
        let display = path.to_string_lossy();
        let mut command = Command::new(&self.program);
        let mut injected = false;
        for arg in &self.args {
            if arg.contains("{path}") {
                command.arg(arg.replace("{path}", &display));
                injected = true;
            } else {
                command.arg(arg);
            }
        }
        if !injected {
            command.arg(path);
        }
        command
    }

    /// Launches the editor for `path` without waiting for it to exit.
    pub fn open(&self, path: &Path) -> Result<(), EditorError> {
        let mut command = self.command_for(path);
        command
            .spawn()
            .map(drop)
            .map_err(|source| EditorError::Spawn {
                program: self.program.clone(),
                path: path.display().to_string(),
                source,
            })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{EditorError, EditorLauncher};

    #[test]
    fn command_appends_the_path_when_no_placeholder_exists() {
        let launcher = EditorLauncher::parse("code --wait").expect("valid editor");
        let command = launcher.command_for(Path::new("/tmp/file with spaces.md"));
        assert_eq!(command.get_program(), "code");
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert_eq!(args, ["--wait", "/tmp/file with spaces.md"]);
    }

    #[test]
    fn command_replaces_the_path_placeholder_once() {
        let launcher = EditorLauncher::parse("subl --goto {path}:1").expect("valid editor");
        let command = launcher.command_for(Path::new("/tmp/demo.md"));
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert_eq!(args, ["--goto", "/tmp/demo.md:1"]);
        assert!(!args.iter().any(|arg| arg == "/tmp/demo.md"));
    }

    #[test]
    fn empty_command_line_is_rejected() {
        assert!(matches!(
            EditorLauncher::parse("   "),
            Err(EditorError::EmptyCommand)
        ));
    }
}
