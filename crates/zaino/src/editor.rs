//! Shared external-editor launcher (`DESIGN.md` §10.6).
//!
//! Tokens are split before placeholders are substituted so a path with spaces stays one
//! argument. File opens pass a line; directory opens pass `None`.

use crate::daemon_client::ssh::validate_ssh_destination;
use crate::model::ClientSettings;
use crate::model::settings::relay::{EditorSettings, validate_url_template};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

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

/// Result of one editor action; URL targets are opened by the UI with `open_url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditorLaunch {
    /// A subprocess was started to open the file.
    Opened,
    /// The UI must open this URL with the platform opener.
    Url(String),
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
    let encode_url_path = is_url_token(token);
    let mut output = String::with_capacity(token.len());
    let mut index = 0;
    while index < token.len() {
        let rest = &token[index..];
        if let Some(consumed) =
            substitute_once(rest, path, line, host, encode_url_path, &mut output)
        {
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

fn is_url_token(token: &str) -> bool {
    token.find("://").is_some_and(|pos| {
        pos > 0
            && token[..pos]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    })
}

fn push_percent_encoded_url_path(path: &str, output: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    for (index, segment) in path.split('/').enumerate() {
        if index > 0 {
            output.push('/');
        }
        for byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                output.push(char::from(*byte));
            } else {
                output.push('%');
                output.push(char::from(HEX[usize::from(byte >> 4)]));
                output.push(char::from(HEX[usize::from(byte & 0x0F)]));
            }
        }
    }
}

fn substitute_once(
    rest: &str,
    path: &str,
    line: Option<u32>,
    host: Option<&str>,
    encode_url_path: bool,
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
        if encode_url_path {
            push_percent_encoded_url_path(path, output);
        } else {
            output.push_str(path);
        }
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum EditorMode {
    #[default]
    Command,
    Url,
    Disabled(&'static str),
}

const RELAY_EDITOR_NOT_CONFIGURED: &str =
    "Set an SSH destination or a remote editor URL template for this Relay Daemon in Settings";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Editor {
    template: String,
    host: Option<String>,
    paths: Option<Arc<BTreeMap<String, String>>>,
    remote: bool,
    mode: EditorMode,
}

impl Editor {
    pub(crate) fn new(
        settings: &ClientSettings,
        host: Option<String>,
        paths: Option<Arc<BTreeMap<String, String>>>,
    ) -> Self {
        let Some(daemon) = host else {
            return Self {
                template: settings.local_template().to_owned(),
                host: None,
                paths,
                remote: false,
                mode: EditorMode::Command,
            };
        };
        if let Some(editor) = settings.relay_editor(&daemon) {
            return Self::for_relay(settings, editor, paths);
        }
        Self {
            template: settings.remote_template().to_owned(),
            host: Some(daemon),
            paths,
            remote: true,
            mode: EditorMode::Command,
        }
    }

    fn for_relay(
        settings: &ClientSettings,
        editor: &EditorSettings,
        paths: Option<Arc<BTreeMap<String, String>>>,
    ) -> Self {
        let ssh = editor
            .ssh_destination
            .as_deref()
            .map(str::trim)
            .filter(|destination| !destination.is_empty());
        let url = editor
            .editor_url_template
            .as_deref()
            .map(str::trim)
            .filter(|template| !template.is_empty());
        if let Some(destination) = ssh
            && let Err(reason) = validate_ssh_destination(destination)
        {
            return Self::disabled(reason, paths);
        }
        if let Some(template) = url
            && let Err(reason) = validate_url_template(template)
        {
            return Self::disabled(reason, paths);
        }
        if let Some(destination) = ssh {
            return Self {
                template: settings.remote_template().to_owned(),
                host: Some(destination.to_owned()),
                paths,
                remote: true,
                mode: EditorMode::Command,
            };
        }
        if let Some(template) = url {
            return Self {
                template: template.to_owned(),
                host: None,
                paths,
                remote: true,
                mode: EditorMode::Url,
            };
        }
        Self::disabled(RELAY_EDITOR_NOT_CONFIGURED, paths)
    }

    fn disabled(reason: &'static str, paths: Option<Arc<BTreeMap<String, String>>>) -> Self {
        Self {
            template: String::new(),
            host: None,
            paths,
            remote: true,
            mode: EditorMode::Disabled(reason),
        }
    }

    pub(crate) fn file(&self, root: &str, relative: &str) -> Result<String, &'static str> {
        if relative
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err("Invalid file path");
        }
        if !self.remote && self.paths.is_none() {
            let file = std::path::Path::new(relative);
            if !file
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err("Invalid file path");
            }
            return Ok(std::path::Path::new(root)
                .join(file)
                .to_string_lossy()
                .into_owned());
        }
        self.path(&format!("{}/{relative}", root.trim_end_matches('/')))
    }

    pub(crate) fn path(&self, path: &str) -> Result<String, &'static str> {
        if let EditorMode::Disabled(reason) = self.mode {
            return Err(reason);
        }
        if self.remote
            && matches!(self.mode, EditorMode::Command)
            && self.template.trim().is_empty()
        {
            return Err("Set a remote editor template in Settings");
        }
        if path.starts_with('-') || !is_absolute_path(path) {
            return Err("Invalid file path");
        }
        // Container paths use POSIX separators even on a Windows Client.
        let Some(paths) = &self.paths else {
            return Ok(path.to_owned());
        };
        if path.split('/').any(|part| matches!(part, "." | "..")) {
            return Err("Invalid file path");
        }
        let (host, suffix) = paths
            .iter()
            .filter_map(|(prefix, host)| {
                let suffix = path.strip_prefix(prefix.trim_end_matches('/'))?;
                (suffix.is_empty() || suffix.starts_with('/')).then_some((host, suffix))
            })
            .min_by_key(|(_, suffix)| suffix.len())
            .ok_or("Not mapped to a host path")?;
        if !host.starts_with('/') && !drive_path(host) {
            return Err("Not mapped to a host path");
        }
        if suffix.is_empty() {
            return Ok(host.clone());
        }
        if drive_path(host) {
            if suffix.contains(['\\', ':']) {
                return Err("Invalid file path");
            }
            return Ok(format!(
                "{}{}",
                host.trim_end_matches(['/', '\\']),
                suffix.replace('/', "\\")
            ));
        }
        Ok(format!("{}{suffix}", host.trim_end_matches('/')))
    }
}

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/') || drive_path(path) || unc_path(path)
}

fn drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

fn unc_path(path: &str) -> bool {
    path.starts_with("\\\\") && path.len() > 2 && !path[2..].starts_with('\\')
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
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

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

impl Editor {
    fn url_for(&self, resolved: &str, line: Option<u32>) -> Result<String, &'static str> {
        if !matches!(self.mode, EditorMode::Url) {
            return Err("Remote editor URL template is not configured");
        }
        let url = render_token(self.template.trim(), resolved, line, self.host.as_deref());
        if url.contains(['{', '}']) {
            return Err("Remote editor URL template has an unknown placeholder");
        }
        validate_url_template(&url)?;
        Ok(url)
    }

    pub(crate) fn open(&self, resolved: &str, line: Option<u32>) -> Result<EditorLaunch, String> {
        match self.mode {
            EditorMode::Disabled(reason) => Err(reason.to_owned()),
            EditorMode::Url => self
                .url_for(resolved, line)
                .map(EditorLaunch::Url)
                .map_err(str::to_owned),
            EditorMode::Command => launch(&self.template, resolved, line, self.host.as_deref())
                .map(|()| EditorLaunch::Opened)
                .map_err(|err| err.to_string()),
        }
    }

    pub(crate) async fn open_store_file(
        &self,
        store: PathBuf,
        relative: String,
    ) -> Result<EditorLaunch, String> {
        // Only a native local Store can be checked against the Client filesystem.
        if !self.remote && self.paths.is_none() {
            return launch_store_file(&self.template, store, relative)
                .await
                .map(|()| EditorLaunch::Opened);
        }
        let relative = StoreRelativePath::parse(&relative).ok_or("Invalid Store file path")?;
        let path = self.file(&store.to_string_lossy(), relative.as_str())?;
        self.open(&path, None)
    }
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

    use super::{
        Arc, BTreeMap, ClientSettings, Editor, EditorError, EditorLaunch, build_argv, launch,
        launch_store_file, store_file_path,
    };
    use crate::model::settings::relay::{self, EditorSettings};
    use crate::model::settings::{RemoteDaemon, RemoteTransport};
    use crate::test_support::WATCHDOG;

    fn relay_target() -> relay::Target {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let fields = [
            "ws://localhost".to_owned(),
            URL_SAFE_NO_PAD.encode([1_u8; 32]),
            URL_SAFE_NO_PAD.encode([2_u8; 32]),
            URL_SAFE_NO_PAD.encode([3_u8; 32]),
            String::new(),
        ];
        relay::parse(&fields).expect("relay target").0
    }

    fn relay_settings(editor: EditorSettings) -> (ClientSettings, String) {
        let target = relay_target();
        let id = target.id.clone();
        let settings = ClientSettings {
            daemons: vec![RemoteDaemon {
                transport: RemoteTransport::Relay { target, editor },
                label: "Relay".into(),
            }],
            ..Default::default()
        };
        (settings, id)
    }

    #[test]
    fn relay_editor_uses_ssh_destination() {
        let (settings, daemon) = relay_settings(EditorSettings {
            ssh_destination: Some("me@relay-host".into()),
            editor_url_template: None,
        });
        let settings = ClientSettings {
            editor_preset: crate::model::EditorPreset::Zed,
            ..settings
        };
        let remote = Editor::new(&settings, Some(daemon), None);
        assert_eq!(remote.path("/repo/a b").as_deref(), Ok("/repo/a b"));
        assert_eq!(
            build_argv(
                &remote.template,
                "/repo/a b",
                Some(42),
                remote.host.as_deref()
            ),
            ["zed", "ssh://me@relay-host/repo/a%20b"]
        );
    }

    #[test]
    fn relay_editor_uses_url_template() {
        let (settings, daemon) = relay_settings(EditorSettings {
            ssh_destination: None,
            editor_url_template: Some("https://vscode.dev/tunnel/dev{path}?line={line}".into()),
        });
        let remote = Editor::new(&settings, Some(daemon), None);
        assert_eq!(remote.path("/repo/a b").as_deref(), Ok("/repo/a b"));
        assert_eq!(
            remote.open("/repo/a#b/%2e%2e/file.rs", Some(7)),
            Ok(EditorLaunch::Url(
                "https://vscode.dev/tunnel/dev/repo/a%23b/%252e%252e/file.rs?line=7".into()
            ))
        );
    }

    #[test]
    fn relay_editor_disabled_without_target() {
        let (settings, daemon) = relay_settings(EditorSettings::default());
        let editor = Editor::new(&settings, Some(daemon), None);
        let reason = editor.path("/repo/a").expect_err("no target");
        assert!(reason.contains("SSH destination"), "{reason}");
        assert!(reason.contains("URL template"), "{reason}");
        assert_eq!(editor.file("/repo", "a").err(), Some(reason));

        let (settings, daemon) = relay_settings(EditorSettings {
            ssh_destination: Some("-oProxyCommand=id".into()),
            editor_url_template: None,
        });
        let editor = Editor::new(&settings, Some(daemon), None);
        assert!(
            editor
                .path("/repo/a")
                .expect_err("bad destination")
                .contains("Invalid SSH destination")
        );

        let (settings, daemon) = relay_settings(EditorSettings {
            ssh_destination: None,
            editor_url_template: Some("file:///etc/passwd".into()),
        });
        let editor = Editor::new(&settings, Some(daemon), None);
        assert!(
            editor
                .path("/repo/a")
                .expect_err("bad scheme")
                .contains("http://")
        );
    }

    #[test]
    fn local_and_ssh_editor_unchanged() {
        use crate::model::EditorPreset;

        let settings = ClientSettings {
            editor_preset: EditorPreset::Zed,
            daemons: vec![RemoteDaemon {
                transport: RemoteTransport::SshBridge {
                    destination: "me@old-host".into(),
                },
                label: "Old".into(),
            }],
            ..Default::default()
        };
        let local = Editor::new(&settings, None, None);
        assert_eq!(
            build_argv(&local.template, "/tmp/a b", Some(3), local.host.as_deref()),
            ["zed", "/tmp/a b:3"]
        );
        assert_eq!(local.path("/tmp/a b").as_deref(), Ok("/tmp/a b"));
        assert_eq!(
            local
                .file("/tmp/store", "rules/a.md")
                .as_deref()
                .map(std::path::Path::new),
            Ok(std::path::Path::new("/tmp/store/rules/a.md"))
        );

        let ssh = Editor::new(&settings, Some("me@old-host".into()), None);
        assert_eq!(
            build_argv(&ssh.template, "/srv/a b", Some(3), ssh.host.as_deref()),
            ["zed", "ssh://me@old-host/srv/a%20b"]
        );
        assert_eq!(
            ssh.file("/srv/store", "rules/a.md").as_deref(),
            Ok("/srv/store/rules/a.md")
        );

        let custom = ClientSettings {
            editor_preset: EditorPreset::Custom,
            custom_local_template: "edit {path}:{line}".into(),
            custom_remote_template: "edit-remote {host} {path} {line}".into(),
            ..ClientSettings::default()
        };
        assert_eq!(
            build_argv(
                &Editor::new(&custom, None, None).template,
                "/tmp/a b",
                Some(3),
                None
            ),
            ["edit", "/tmp/a b:3"]
        );
        let ssh = Editor::new(&custom, Some("me@old-host".into()), None);
        assert_eq!(
            build_argv(&ssh.template, "/srv/a b", Some(3), ssh.host.as_deref()),
            ["edit-remote", "me@old-host", "/srv/a b", "3"]
        );
    }

    #[test]
    fn zed_remote_url_percent_encodes_path_segments_and_keeps_ascii_safe_unchanged() {
        let settings = ClientSettings {
            editor_preset: crate::model::EditorPreset::Zed,
            ..Default::default()
        };
        let remote = Editor::new(&settings, Some("me@dev".into()), None);
        for (input, expected) in [
            (
                "/repo/%2e%2e/file.rs",
                "ssh://me@dev/repo/%252e%252e/file.rs",
            ),
            ("/repo/a#b/file.rs", "ssh://me@dev/repo/a%23b/file.rs"),
            ("/repo/a?b=1/file.rs", "ssh://me@dev/repo/a%3Fb%3D1/file.rs"),
            (
                "/repo/plain_ascii-dir.1~2/file.rs",
                "ssh://me@dev/repo/plain_ascii-dir.1~2/file.rs",
            ),
        ] {
            assert_eq!(
                build_argv(&remote.template, input, Some(42), remote.host.as_deref()),
                vec!["zed", expected]
            );
        }
    }

    #[test]
    fn presets_use_first_change_and_bridge_destination_on_remote() {
        use crate::model::EditorPreset;
        for (editor_preset, expected) in [
            (
                EditorPreset::VsCode,
                vec![
                    if cfg!(windows) { "code.cmd" } else { "code" },
                    "--remote",
                    "ssh-remote+me@dev",
                    "--goto",
                    "/repo/a b:42",
                ],
            ),
            (
                EditorPreset::Cursor,
                vec![
                    if cfg!(windows) {
                        "cursor.cmd"
                    } else {
                        "cursor"
                    },
                    "--remote",
                    "ssh-remote+me@dev",
                    "--goto",
                    "/repo/a b:42",
                ],
            ),
            (EditorPreset::Zed, vec!["zed", "ssh://me@dev/repo/a%20b"]),
            (
                EditorPreset::Custom,
                vec!["edit", "me@dev", "/repo/a b", "42"],
            ),
        ] {
            let settings = ClientSettings {
                editor_preset,
                custom_local_template: "edit {path} {line}".into(),
                custom_remote_template: "edit {host} {path} {line}".into(),
                ..Default::default()
            };
            let remote = Editor::new(&settings, Some("me@dev".into()), None);
            assert_eq!(
                build_argv(
                    &remote.template,
                    "/repo/a b",
                    Some(42),
                    remote.host.as_deref()
                ),
                expected
            );
            let local = Editor::new(&settings, None, None);
            let local_args = match editor_preset {
                EditorPreset::VsCode | EditorPreset::Cursor => {
                    vec![expected[0], "--goto", "/repo/a b:42"]
                }
                EditorPreset::Zed => vec!["zed", "/repo/a b:42"],
                EditorPreset::Custom => vec!["edit", "/repo/a b", "42"],
            };
            assert_eq!(
                build_argv(
                    &local.template,
                    "/repo/a b",
                    Some(42),
                    local.host.as_deref()
                ),
                local_args
            );
        }
    }

    #[test]
    fn docker_maps_the_longest_complete_prefix_before_ssh() {
        let paths = BTreeMap::from([
            ("/work".into(), "/srv".into()),
            ("/work/sub/".into(), "/other/".into()),
        ]);
        let editor = Editor::new(
            &ClientSettings::default(),
            Some("dev".into()),
            Some(Arc::new(paths)),
        );
        assert_eq!(editor.path("/work/sub/a b").as_deref(), Ok("/other/a b"));
        assert_eq!(
            editor.path("/work/subdir/a").as_deref(),
            Ok("/srv/subdir/a")
        );
        assert_eq!(editor.path("/work2/a"), Err("Not mapped to a host path"));
        assert!(editor.path("/work/../bad").is_err());
    }

    #[test]
    fn local_docker_desktop_uses_drive_path_without_ssh() {
        let paths = BTreeMap::from([("/work".into(), r"C:\My Files\".into())]);
        let editor = Editor::new(&ClientSettings::default(), None, Some(Arc::new(paths)));
        assert_eq!(editor.path("/work/a/b").as_deref(), Ok(r"C:\My Files\a\b"));
        assert!(editor.path(r"/work/a\..\..\bad").is_err());
    }

    #[test]
    fn empty_custom_remote_template_disables_only_remote_files() {
        let settings = ClientSettings {
            editor_preset: crate::model::EditorPreset::Custom,
            custom_remote_template: "  ".into(),
            ..Default::default()
        };
        assert_eq!(
            Editor::new(&settings, Some("dev".into()), None).path("/a"),
            Err("Set a remote editor template in Settings")
        );
        assert!(Editor::new(&settings, None, None).path("/a").is_ok());
    }

    #[test]
    fn remote_file_uses_daemon_separators_and_rejects_traversal() {
        let editor = Editor::new(&ClientSettings::default(), Some("dev".into()), None);
        assert_eq!(editor.file("/repo/", "dir/a").as_deref(), Ok("/repo/dir/a"));
        for invalid in ["/absolute", "../other", "x/../y", ""] {
            assert!(editor.file("/repo", invalid).is_err());
        }
    }

    #[test]
    fn remote_paths_cannot_be_editor_flags() {
        let editor = Editor::new(&ClientSettings::default(), Some("dev".into()), None);
        assert!(editor.path("--install-extension").is_err());
    }

    #[test]
    fn local_paths_cannot_be_editor_flags_and_must_be_absolute() {
        let editor = Editor::new(&ClientSettings::default(), None, None);
        assert!(editor.path("--install-extension").is_err());
        assert!(editor.path("-n").is_err());
        assert!(editor.path("relative/path.txt").is_err());
        assert_eq!(editor.path("/tmp/a.txt").as_deref(), Ok("/tmp/a.txt"));
        assert_eq!(
            editor.path(r"C:\work\a.txt").as_deref(),
            Ok(r"C:\work\a.txt")
        );
        assert_eq!(
            editor.path(r"\\server\share\a.txt").as_deref(),
            Ok(r"\\server\share\a.txt")
        );
    }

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
            tokio::time::timeout(WATCHDOG, async {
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
