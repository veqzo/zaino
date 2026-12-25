//! Materializes an adapter's private Session plan and keeps failed starts off disk.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, ensure};
use serde_json::Value;
use zaino_config::{SecretMap, load_store};
use zaino_harness::{
    AcpLaunchSpec, FilePermissions, GenerationContext, SessionConfigError, TargetPlatform,
};

use crate::generate::approval::{ApprovedCommands, record_refusals};
use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::generate::{install_hook_script, load_secrets};
use crate::identity::{read_env_machine, resolve_machine_identity, resolve_machine_role};
use crate::paths::{
    DaemonPaths, create_private_dir_all, is_strictly_within, paths_lexically_equal,
};

use super::adapter::SessionHarnessAdapter;
use super::credential_relay::{self, RelayedLink, Repair};

pub(super) struct PreparedLaunch {
    pub(super) authorization: Option<String>,
    pub(super) spec: AcpLaunchSpec,
    pub(super) metadata: Value,
    pub(super) role: Option<String>,
    pub(super) effective_config: Option<zaino_protocol::SessionEffectiveConfig>,
    pub(super) applied_policies: Option<Vec<String>>,
    pub(super) policy_rules_unenforced: Option<bool>,
    pub(super) secrets: Option<SecretMap>,
    /// Shared login links to relay while the Session process runs.
    pub(super) credential_links: Vec<RelayedLink>,
    new_dir: Option<NewConfigDir>,
}

impl PreparedLaunch {
    pub(super) fn keep_config(&mut self) {
        if let Some(dir) = self.new_dir.take() {
            dir.keep();
        }
    }
}

#[derive(Default)]
struct NewConfigDir {
    config_dir: Option<PathBuf>,
    created_dirs: Vec<PathBuf>,
}

impl NewConfigDir {
    fn keep(mut self) {
        self.config_dir = None;
        self.created_dirs.clear();
    }
}

impl Drop for NewConfigDir {
    fn drop(&mut self) {
        if let Some(config) = self.config_dir.take()
            && let Err(error) = remove_config(&config)
        {
            tracing::warn!(%error, path = %config.display(), "failed to remove Session config after start failure");
            return;
        }
        for dir in self.created_dirs.drain(..).rev() {
            if let Err(error) = remove_created_dir(&dir) {
                tracing::warn!(%error, path = %dir.display(), "failed to remove Session directory after start failure");
            }
        }
    }
}

pub(super) fn prepare(
    adapter: &dyn SessionHarnessAdapter,
    paths: &DaemonPaths,
    cwd: &Path,
    root: &Path,
    role: Option<String>,
    env_role: Option<&str>,
    (previous, endpoint): (Option<bool>, std::net::SocketAddr),
) -> anyhow::Result<PreparedLaunch> {
    let resume = previous.is_some();
    let mut launch = PreparedLaunch {
        authorization: None,
        spec: adapter.launch_spec(cwd),
        metadata: Value::Null,
        role,
        effective_config: None,
        applied_policies: None,
        policy_rules_unenforced: None,
        secrets: None,
        credential_links: Vec::new(),
        new_dir: None,
    };
    let root = existing_config_dir(paths, root, resume)?;
    if let Some(harness) = adapter.config_harness()
        && let Some(native_launch) =
            harness.session_config_launch(&std::path::absolute(root.as_ref())?)?
    {
        let root = root.as_ref();
        let (secrets, warnings) = load_secrets(paths)?;
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        let login = harness
            .session_login_var()
            .map(|name| {
                secrets
                    .get(name)
                    .filter(|token| !token.trim().is_empty())
                    .map(|value| (name, value))
                    .with_context(|| format!("{name} is required to start this Session"))
            })
            .transpose()?;
        if launch.role.is_none() && !resume {
            launch.role = resolve_machine_role(paths, env_role)?.map(|role| role.id);
        }
        let config_exists = match std::fs::symlink_metadata(root) {
            Ok(meta) => {
                ensure!(
                    resume && meta.is_dir() && !meta.file_type().is_symlink(),
                    "Session config path is already in use"
                );
                true
            }
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        validate_location(paths, root)?;
        // A resumed Harness needs its native conversation data in the original directory.
        let mut enabled = previous.unwrap_or(false);
        if !config_exists {
            let store = load_store(paths.store_root())?;
            let role = launch
                .role
                .as_deref()
                .filter(|role| *role != "Default")
                .map(|role| {
                    store
                        .structured
                        .resolve_role(role)
                        .with_context(|| format!("unknown Role `{role}`"))
                })
                .transpose()?;
            enabled = previous.unwrap_or_else(|| {
                role.is_some_and(zaino_config::RoleEntry::includes_orchestration)
            });
            let machine = resolve_machine_identity(paths, read_env_machine()?.as_deref())?.name;
            // Hook approvals bind the script's content-addressed Machine path.
            let hook_script_dir = paths.data_dir().join("approved-hook-scripts");
            let ctx = GenerationContext {
                store: &store,
                store_root: paths.store_root(),
                hook_script_dir: Some(&hook_script_dir),
                machine: &machine,
                role,
                home_dir: paths.home_dir(),
                native_paths: &paths.native_override_paths(),
                secrets: &secrets,
                platform: TargetPlatform::current(),
            };
            let approvals = ApprovedCommands::read(paths)?;
            let mut refused = Vec::new();
            let plan = harness.plan_session_config(&ctx, root, &mut |command| {
                if let Some(entry) = approvals.refusal(&command, &secrets) {
                    refused.push(entry);
                    return false;
                }
                true
            });
            if let Err(error @ SessionConfigError::Unapproved(_)) = &plan {
                record_refusals(paths, refused).map_err(|write| {
                    anyhow::anyhow!("{error} Failed to record pending approvals: {write}")
                })?;
            }
            let files = plan?.context("missing Session config plan")?;
            launch.effective_config = Some(crate::status::session_config(
                paths,
                &machine,
                &store,
                &crate::status::EffectiveConfigRequest {
                    dir: cwd,
                    harness,
                    role: launch.role.as_deref(),
                    machine_role: None,
                    probe_project_mcp: false,
                },
            )?);
            launch.applied_policies = Some(files.applied_policies);
            launch.policy_rules_unenforced = Some(files.policy_rules_unenforced);
            let mut new_dir = NewConfigDir::default();
            create_session_location(paths, root, &mut new_dir)?;
            launch.new_dir = Some(new_dir);
            for link in harness.session_credential_links(paths.home_dir(), root) {
                launch
                    .credential_links
                    .push(RelayedLink::install(root, link)?);
            }
            if let Some(scripts) = files.hook_scripts {
                for (path, contents) in scripts.into_approved_files() {
                    install_hook_script(paths, &path, &contents).with_context(|| {
                        format!(
                            "failed to install approved hook script `{}`",
                            path.display()
                        )
                    })?;
                }
            }
            for file in files.files {
                let relative = file.path.strip_prefix(root)?;
                ensure!(
                    relative
                        .components()
                        .all(|part| matches!(part, Component::Normal(_))),
                    "invalid Session config path"
                );
                let parent = file.path.parent().context("missing Session file parent")?;
                create_private_dir_all(parent)?;
                write_bytes_atomic_nofollow(&file.path, &file.contents, FilePermissions::UserOnly)
                    .with_context(|| {
                        format!("failed to write Session file `{}`", file.path.display())
                    })?;
            }
        }
        if config_exists {
            for link in harness.session_credential_links(paths.home_dir(), root) {
                let (link, repair) = RelayedLink::resume(root, link)?;
                if repair == Repair::Discarded {
                    tracing::info!(root = %root.display(), "dropped Session login copy left by a stopped Session");
                }
                launch.credential_links.push(link);
            }
        }
        if enabled {
            launch.authorization = configure_server(root, &native_launch, endpoint, config_exists)?;
        }
        launch.spec = native_launch.launch;
        if let Some((name, value)) = login {
            launch.spec.env.insert(name.to_owned(), value.to_owned());
        }
        launch.metadata = native_launch.metadata;
        launch.secrets = Some(secrets);
    }
    if let Some(program) = paths.programs().session_override(&launch.spec.program) {
        launch.spec.program = program.command().into();
        launch.spec.args.splice(
            0..0,
            program
                .leading_args()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
    }
    Ok(launch)
}

fn configure_server(
    root: &Path,
    native: &zaino_harness::SessionConfigLaunch,
    endpoint: std::net::SocketAddr,
    resume: bool,
) -> anyhow::Result<Option<String>> {
    use base64::Engine as _;
    let path = root.join(native.mcp_path);
    let parent = path.parent().context("missing MCP parent")?;
    if parent != root && parent.try_exists()? {
        ensure!(parent.symlink_metadata()?.is_dir(), "invalid MCP directory");
    }
    let mut document: Value = match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "invalid MCP configuration");
            serde_json::from_slice(&std::fs::read(&path)?)?
        }
        Err(err) if err.kind() == ErrorKind::NotFound && resume => return Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => serde_json::json!({"mcpServers":{}}),
        Err(err) => return Err(err.into()),
    };
    let existing = &document["mcpServers"]["orchestration"];
    if resume
        && !existing["url"]
            .as_str()
            .is_some_and(|s| s.starts_with("http://127.0.0.1:") && s.ends_with("/mcp"))
    {
        return Ok(None);
    }
    ensure!(
        resume || existing.is_null(),
        "orchestration MCP name already in use"
    );
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot generate Session credential"))?;
    let auth = format!(
        "Bearer {}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    );
    document["mcpServers"]["orchestration"] =
        (native.http_server)(format!("http://{endpoint}/mcp"), auth.clone());
    create_private_dir_all(parent)?;
    write_bytes_atomic_nofollow(
        &path,
        &serde_json::to_vec(&document)?,
        FilePermissions::UserOnly,
    )?;
    Ok(Some(auth))
}

/// Aligns the login links of an idle Session directory at Daemon start.
pub(super) fn sweep_credential_links(
    paths: &DaemonPaths,
    harness: zaino_harness::Harness,
    root: &Path,
) -> std::io::Result<()> {
    if harness
        .session_credential_links(paths.home_dir(), root)
        .is_empty()
    {
        return Ok(());
    }
    let root = existing_config_dir(paths, root, true)?;
    if std::fs::symlink_metadata(root.as_ref()).is_ok_and(|meta| meta.is_dir()) {
        credential_relay::sweep(
            root.as_ref(),
            harness.session_credential_links(paths.home_dir(), root.as_ref()),
        );
    }
    Ok(())
}

// Sessions created before the shared layout keep their original native data directory.
fn existing_config_dir<'a>(
    paths: &DaemonPaths,
    root: &'a Path,
    resume: bool,
) -> std::io::Result<std::borrow::Cow<'a, Path>> {
    if resume
        && std::fs::symlink_metadata(root).is_err_and(|error| error.kind() == ErrorKind::NotFound)
    {
        let id = root
            .parent()
            .and_then(Path::file_name)
            .ok_or_else(|| std::io::Error::other("missing Session ID"))?;
        let previous = paths.data_dir().join("session-configs").join(id);
        match std::fs::symlink_metadata(&previous) {
            Ok(_) => return Ok(std::borrow::Cow::Owned(previous)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(std::borrow::Cow::Borrowed(root))
}

pub(super) fn validate_login_file(source: &Path) -> anyhow::Result<()> {
    let meta = std::fs::metadata(source)
        .with_context(|| format!("cannot access native login file `{}`", source.display()))?;
    #[cfg(unix)]
    let shared = {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o077 != 0
    };
    #[cfg(not(unix))]
    let shared = false;
    ensure!(
        meta.is_file() && !shared,
        "native login file `{}` must be a regular file with user-only permissions",
        source.display()
    );
    Ok(())
}

fn validate_location(paths: &DaemonPaths, root: &Path) -> anyhow::Result<()> {
    let data = paths.data_dir().canonicalize()?;
    match paths.store_root().as_path().canonicalize() {
        Ok(store) => ensure!(
            !paths_lexically_equal(&data, &store) && !is_strictly_within(&data, &store),
            "Session config requires a data directory outside the Store"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut parent = data;
    let relative = root.strip_prefix(paths.data_dir())?;
    let mut missing = false;
    for component in relative
        .parent()
        .context("missing Session config parent")?
        .components()
    {
        let Component::Normal(name) = component else {
            anyhow::bail!("invalid Session config parent");
        };
        if missing {
            continue;
        }
        parent.push(name);
        match std::fs::symlink_metadata(&parent) {
            Ok(meta) => ensure!(
                meta.is_dir()
                    && !meta.file_type().is_symlink()
                    && paths_lexically_equal(&parent.canonicalize()?, &parent),
                "invalid Session config parent"
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => missing = true,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn create_session_location(
    paths: &DaemonPaths,
    root: &Path,
    guard: &mut NewConfigDir,
) -> std::io::Result<()> {
    let mut parent = paths.data_dir().canonicalize()?;
    let relative = root
        .strip_prefix(paths.data_dir())
        .map_err(|_| std::io::Error::other("Session config outside data directory"))?;
    for component in relative
        .parent()
        .ok_or_else(|| std::io::Error::other("missing Session config parent"))?
        .components()
    {
        let Component::Normal(name) = component else {
            return Err(std::io::Error::other("invalid Session config parent"));
        };
        parent.push(name);
        match std::fs::symlink_metadata(&parent) {
            Ok(meta) => {
                if !(meta.is_dir()
                    && !meta.file_type().is_symlink()
                    && paths_lexically_equal(&parent.canonicalize()?, &parent))
                {
                    return Err(std::io::Error::other("invalid Session config parent"));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                create_config_dir(&parent)?;
                guard.created_dirs.push(parent.clone());
            }
            Err(error) => return Err(error),
        }
    }
    create_config_dir(root)?;
    guard.config_dir = Some(root.to_owned());
    Ok(())
}

fn create_config_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

/// Removes an empty directory that this start created, never a Session store directory.
fn remove_created_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    for name in ["meta.json", "events.jsonl"] {
        match std::fs::symlink_metadata(path.join(name)) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(super) fn archive(paths: &DaemonPaths, root: &Path) -> anyhow::Result<()> {
    let root = existing_config_dir(paths, root, true)?;
    let root = root.as_ref();
    if std::fs::symlink_metadata(root).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        return Ok(());
    }
    validate_location(paths, root)?;
    remove_config(root)?;
    Ok(())
}

fn remove_config(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => remove_dir_nofollow(path),
        Ok(_) => Err(std::io::Error::other(
            "refusing to remove a non-directory Session config path",
        )),
    }
}

fn remove_dir_nofollow(path: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        let meta = std::fs::symlink_metadata(&child)?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            remove_dir_nofollow(&child)?;
        } else {
            match std::fs::remove_file(&child) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}
