//! Shared external-editor launcher (`DESIGN.md` §10.6).
//!
//! Tokens are split before placeholders are substituted so a path with spaces stays one
//! argument. File opens pass a line; directory opens pass `None`.

use std::path::PathBuf;
use std::process::Stdio;

use thiserror::Error;
use tokio::process::Command;

/// Errors produced while launching the configured editor.
#[derive(Debug, Error)]
pub(crate) enum EditorError {
    /// The template contained no command tokens.
    #[error("editor command template is empty")]
    EmptyTemplate,
    /// The whitespace-separated template cannot express a quoted program.
    #[error("editor command templates do not support quoted executable paths")]
    QuotedProgram,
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
/// When `line` is `None` a `:{line}` or `{line}` suffix is removed, and a flag token
/// immediately before a lone `{line}` token is dropped too. A flag token is a token that
/// starts with `-`.
pub(crate) fn build_argv(
    template: &str,
    path: &str,
    line: Option<u32>,
    host: Option<&str>,
) -> Vec<String> {
    let mut argv = Vec::new();
    for token in template.split_whitespace() {
        if line.is_none() && token == "{line}" {
            if argv
                .last()
                .is_some_and(|previous: &String| previous.starts_with('-'))
            {
                argv.pop();
            }
            continue;
        }
        argv.push(render_token(token, path, line, host));
    }
    argv
}

/// Substitutes every placeholder in one pass so replacement values are never re-scanned.
fn render_token(token: &str, path: &str, line: Option<u32>, host: Option<&str>) -> String {
    let mut output = String::with_capacity(token.len());
    let mut index = 0;
    while index < token.len() {
        let rest = &token[index..];
        if let Some(consumed) = substitute_once(rest, path, line, host, &mut output) {
            index += consumed;
            continue;
        }
        if let Some(character) = rest.chars().next() {
            output.push(character);
            index += character.len_utf8();
        } else {
            break;
        }
    }
    output
}

fn substitute_once(
    rest: &str,
    path: &str,
    line: Option<u32>,
    host: Option<&str>,
    output: &mut String,
) -> Option<usize> {
    match line {
        Some(line) if rest.starts_with("{line}") => {
            output.push_str(&line.to_string());
            return Some("{line}".len());
        }
        None if rest.starts_with(":{line}") => {
            return Some(":{line}".len());
        }
        None if rest.starts_with("{line}") => {
            return Some("{line}".len());
        }
        _ => {}
    }
    if rest.starts_with("{path}") {
        output.push_str(path);
        return Some("{path}".len());
    }
    if let Some(host) = host
        && rest.starts_with("{host}")
    {
        output.push_str(host);
        return Some("{host}".len());
    }
    None
}

/// Spawns the editor and reaps the child in the background.
///
/// Templates use whitespace-separated tokens. A quoted executable path is rejected
/// before spawning, while an expanded path operand can contain whitespace.
///
/// `tokio::process::Command::spawn` is synchronous and returns immediately; it does not
/// wait for the editor process. The child is reaped by a detached task, so call this from
/// a Tokio runtime context.
pub(crate) fn launch(
    template: &str,
    path: &str,
    line: Option<u32>,
    host: Option<&str>,
) -> Result<(), EditorError> {
    if template.trim_start().starts_with(['"', '\'']) {
        return Err(EditorError::QuotedProgram);
    }
    let argv = build_argv(template, path, line, host);
    let Some((program, rest)) = argv.split_first() else {
        return Err(EditorError::EmptyTemplate);
    };
    let executable = program.clone();

    let mut command = Command::new(program);
    command
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = command.spawn().map_err(|source| EditorError::Spawn {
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

/// Resolves a Store file on a blocking worker, then passes its absolute path to the editor.
pub(crate) async fn launch_store_file(
    template: &str,
    store: PathBuf,
    relative: String,
) -> Result<(), String> {
    let path = tokio::task::spawn_blocking(move || crate::ui::store_file_path(&store, &relative))
        .await
        .map_err(|err| format!("Could not resolve Store file: {err}"))?
        .ok_or_else(|| "Store file is missing or its path is invalid".to_owned())?;
    launch(template, &path.to_string_lossy(), None, None).map_err(|err| err.to_string())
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
    fn directory_opens_do_not_append_a_line_number_or_leave_a_flag() {
        let argv = build_argv("code --goto {path}:{line}", "/home/me/My Files", None, None);
        assert_eq!(argv, ["code", "--goto", "/home/me/My Files"]);

        let zed = build_argv("zed {path}:{line}", "/tmp/store", None, None);
        assert_eq!(zed, ["zed", "/tmp/store"]);

        let custom = build_argv("my-editor --line {line} {path}", "/tmp/store", None, None);
        assert_eq!(custom, ["my-editor", "/tmp/store"]);
    }

    #[test]
    fn substitutes_each_placeholder_exactly_once_per_token() {
        let argv = build_argv("editor {path} --label {path}", "/tmp/{path}", None, None);
        assert_eq!(argv, ["editor", "/tmp/{path}", "--label", "/tmp/{path}"]);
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

    #[test]
    fn empty_template_is_reported_instead_of_silently_ignored() {
        let result = launch("", "/tmp/a.md", Some(1), None);
        assert!(matches!(result, Err(EditorError::EmptyTemplate)));
    }

    #[tokio::test]
    async fn quoted_editor_program_with_spaces_is_rejected_before_spawn() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let program = tmp.path().join(if cfg!(windows) {
            "test editor.exe"
        } else {
            "test editor"
        });
        std::fs::copy(std::env::current_exe()?, &program)?;
        let target = "--option-like file.md";
        let template = format!("\"{}\" -- {{path}}", program.display());
        assert!(matches!(
            launch(&template, target, None, None),
            Err(EditorError::QuotedProgram)
        ));
        assert_eq!(
            build_argv("editor -- {path}", target, None, None),
            ["editor", "--", target]
        );
        Ok(())
    }
}
