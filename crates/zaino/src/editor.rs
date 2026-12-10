//! Shared external-editor launcher (`DESIGN.md` §10.6).
//!
//! Tokens are split before placeholders are substituted so a path with spaces stays one
//! argument. File opens pass a line; directory opens pass `None`.

use std::process::Stdio;
use std::time::Duration;

use thiserror::Error;
use tokio::process::Command;

/// Maximum time allowed for spawning the editor process.
pub(crate) const SPAWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors produced while launching the configured editor.
#[derive(Debug, Error)]
pub(crate) enum EditorError {
    /// The template contained no command tokens.
    #[error("editor command template is empty")]
    EmptyTemplate,
    /// Spawning the editor timed out.
    #[error("editor launch timed out after {}s", SPAWN_TIMEOUT.as_secs())]
    SpawnTimeout,
    /// Spawning the editor failed.
    #[error("failed to launch editor `{program}`: {source}")]
    Spawn {
        /// Program token.
        program: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

/// Splits `template` into argv tokens, then substitutes placeholders inside each token.
///
/// When `line` is `None` a `:{line}` or `{line}` suffix is removed so directories do not
/// receive a trailing line number.
pub(crate) fn build_argv(
    template: &str,
    path: &str,
    line: Option<u32>,
    host: Option<&str>,
) -> Vec<String> {
    template
        .split_whitespace()
        .map(|token| {
            let mut token = token.replace("{path}", path);
            if let Some(line_number) = line {
                token = token.replace("{line}", &line_number.to_string());
            } else {
                token = token.replace(":{line}", "");
                token = token.replace("{line}", "");
            }
            if let Some(host) = host {
                token = token.replace("{host}", host);
            }
            token
        })
        .filter(|token| !token.is_empty())
        .collect()
}

/// Spawns the editor and reaps the child in the background.
pub(crate) async fn launch(
    template: &str,
    path: &str,
    line: Option<u32>,
    host: Option<&str>,
) -> Result<(), EditorError> {
    let argv = build_argv(template, path, line, host);
    let Some((program, rest)) = argv.split_first() else {
        return Err(EditorError::EmptyTemplate);
    };
    let executable = program.clone();

    let mut command = Command::new(program);
    command
        .kill_on_drop(true)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let spawn_result = tokio::time::timeout(SPAWN_TIMEOUT, async move { command.spawn() }).await;
    let mut child = spawn_result
        .map_err(|_| EditorError::SpawnTimeout)?
        .map_err(|source| EditorError::Spawn {
            program: executable,
            source,
        })?;

    tokio::spawn(async move {
        if let Err(err) = child.wait().await {
            tracing::warn!(error = %err, "failed while reaping editor process");
        }
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{EditorError, build_argv, launch};

    #[test]
    fn tokenizes_first_and_keeps_a_path_with_spaces_as_one_argument() {
        let argv = build_argv(
            "code --goto {path}:{line}",
            "/home/me/My Files/config.md",
            Some(12),
            None,
        );
        assert_eq!(argv, ["code", "--goto", "/home/me/My Files/config.md:12"]);
    }

    #[test]
    fn directory_opens_do_not_append_a_line_number() {
        let argv = build_argv("code --goto {path}:{line}", "/home/me/My Files", None, None);
        assert_eq!(argv, ["code", "--goto", "/home/me/My Files"]);

        let zed = build_argv("zed {path}:{line}", "/tmp/store", None, None);
        assert_eq!(zed, ["zed", "/tmp/store"]);

        let custom = build_argv("my-editor --line {line} {path}", "/tmp/store", None, None);
        assert_eq!(custom, ["my-editor", "--line", "/tmp/store"]);
    }

    #[test]
    fn substitutes_the_remote_host_token() {
        let argv = build_argv(
            "code --remote ssh-remote+{host} {path}:{line}",
            "/srv/zaino/rules/a.md",
            Some(4),
            Some("vps"),
        );
        assert_eq!(
            argv,
            [
                "code",
                "--remote",
                "ssh-remote+vps",
                "/srv/zaino/rules/a.md:4"
            ]
        );
    }

    #[tokio::test]
    async fn empty_template_is_reported_instead_of_silently_ignored() {
        let result = launch("", "/tmp/a.md", Some(1), None).await;
        assert!(matches!(result, Err(EditorError::EmptyTemplate)));
    }
}
