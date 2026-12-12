//! Shared external-editor launcher (`DESIGN.md` §10.6).
//!
//! Tokens are split before placeholders are substituted so a path with spaces stays one
//! argument. File opens pass a line; directory opens pass `None`.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use thiserror::Error;
use tokio::process::Command;
use zaino_protocol::StoreRelativePath;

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
    let path = tokio::task::spawn_blocking(move || store_file_path(&store, &relative))
        .await
        .map_err(|err| format!("Could not resolve Store file: {err}"))?
        .ok_or_else(|| "Store file is missing or its path is invalid".to_owned())?;
    launch(template, &path.to_string_lossy(), None, None).map_err(|err| err.to_string())
}

fn store_file_path(store_root: &Path, relative_file: &str) -> Option<PathBuf> {
    let relative = StoreRelativePath::parse(relative_file)?;
    if !store_root.is_absolute() {
        return None;
    }
    let mut path = store_root.to_path_buf();
    if is_editor_path_link(&std::fs::symlink_metadata(&path).ok()?) {
        return None;
    }
    for component in relative.as_str().split('/') {
        path.push(component);
        if is_editor_path_link(&std::fs::symlink_metadata(&path).ok()?) {
            return None;
        }
    }
    path.is_file().then_some(path)
}

fn is_editor_path_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{EditorError, build_argv, launch, launch_store_file, store_file_path};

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

    #[test]
    fn editor_paths_must_be_store_relative_and_normal() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let root = tmp.path();
        let valid = root.join("skills/alpha/SKILL.md");
        std::fs::create_dir_all(valid.parent().expect("skill parent")).expect("skill directory");
        std::fs::write(&valid, b"# Skill\n").expect("skill file");
        // HFS+ ignores U+200C, so this spelling can resolve to the Git
        // metadata directory even though the file exists under the literal name.
        let alias_dir = root.join(".g\u{200c}it");
        std::fs::create_dir_all(&alias_dir).expect("alias directory");
        std::fs::write(alias_dir.join("config"), b"[core]\n").expect("alias file");
        assert_eq!(store_file_path(root, "skills/alpha/SKILL.md"), Some(valid));
        assert!(store_file_path(root, "/etc/passwd").is_none());
        assert!(store_file_path(root, "../escape.md").is_none());
        assert!(store_file_path(root, "skills/../../escape.md").is_none());
        assert!(store_file_path(root, "-rf").is_none());
        assert!(store_file_path(root, "").is_none());
        assert!(store_file_path(root, ".g\u{200c}it/config").is_none());
        assert!(store_file_path(Path::new("relative-store"), "skills/alpha/SKILL.md").is_none());
    }

    #[tokio::test]
    async fn store_editor_records_package_and_config_paths_and_refuses_escapes() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let store = tmp.path().join("store");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&store).expect("Store");
        std::fs::create_dir(&outside).expect("outside directory");
        let sentinel = outside.join("keep.md");
        std::fs::write(&sentinel, b"outside").expect("sentinel");
        let link = store.join("linked");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .status()
                .expect("mklink")
                .success()
        );
        #[cfg(not(any(unix, windows)))]
        std::fs::create_dir(&link).expect("linked directory placeholder");

        #[cfg(windows)]
        let template = "powershell.exe -NoProfile -NonInteractive -Command Copy-Item -LiteralPath '{path}' -Destination '{path}.record'";
        #[cfg(not(windows))]
        let template = "/bin/cp {path} {path}.record";

        let fixtures = ["skills/demo package/SKILL.md", "rules/keep.md"];
        for relative in fixtures {
            let path = store.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("Store directory");
            std::fs::write(&path, relative.as_bytes()).expect("regular Store file");
        }

        let absolute = sentinel.to_str().expect("absolute sentinel path");
        for invalid in [
            absolute,
            "../outside/keep.md",
            "-keep.md",
            "linked/keep.md",
            ".GIT/config",
            ".g\u{200c}it/config",
            "skills/./demo package/SKILL.md",
            "rules/keep.md.",
        ] {
            assert!(
                launch_store_file(template, store.clone(), invalid.to_owned())
                    .await
                    .is_err(),
                "editor must refuse {invalid}"
            );
        }

        assert!(!outside.join("keep.md.record").exists());
        for relative in fixtures {
            let path = store.join(relative);
            let record = store.join(format!("{relative}.record"));
            assert!(!record.exists());
            launch_store_file(template, store.clone(), relative.to_owned())
                .await
                .expect("launch editor");
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    if std::fs::read(&record).is_ok_and(|contents| contents == relative.as_bytes())
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("editor must record the exact Store path");
            assert_eq!(
                std::fs::read(path).expect("read Store file"),
                relative.as_bytes()
            );
        }
        assert_eq!(std::fs::read(&sentinel).expect("sentinel"), b"outside");
    }
}
