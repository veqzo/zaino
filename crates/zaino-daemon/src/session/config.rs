//! Materializes an adapter's private Session plan and keeps failed starts off disk.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, ensure};
use serde_json::Value;
use zaino_config::SecretMap;
use zaino_harness::load_store;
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
    pub(super) login_mode: zaino_harness::LoginMode,
    pub(super) orchestration: bool,
    pub(super) authorization: Option<String>,
    pub(super) spec: AcpLaunchSpec,
    pub(super) metadata: Value,
    pub(super) system_prompt: Option<String>,
    pub(super) native_program_env: Option<&'static str>,
    pub(super) mcp_servers: Vec<Value>,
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
        if let Some(mut dir) = self.new_dir.take() {
            dir.0 = None;
        }
    }
}

struct NewConfigDir(Option<PathBuf>);

impl Drop for NewConfigDir {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else {
            return;
        };
        if let Err(error) = remove_config(&path) {
            tracing::warn!(%error, path = %path.display(), "failed to remove Session config after start failure");
            return;
        }
        // `sess-N` goes too, but only when nothing else is in it.
        if let Some(session) = path.parent() {
            remove_empty_session_dir(session);
        }
    }
}

fn remove_empty_session_dir(session: &Path) {
    if let Err(error) = std::fs::remove_dir(session)
        && !matches!(
            error.kind(),
            ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
        )
    {
        tracing::warn!(%error, path = %session.display(), "failed to remove Session directory after start failure");
    }
}

pub(super) fn prepare(
    adapter: &dyn SessionHarnessAdapter,
    paths: &DaemonPaths,
    cwd: &Path,
    root: &Path,
    role: Option<String>,
    env_role: Option<&str>,
    (previous, endpoint): (
        Option<(bool, zaino_harness::LoginMode)>,
        std::net::SocketAddr,
    ),
) -> anyhow::Result<PreparedLaunch> {
    let resume = previous.is_some();
    let login_mode = previous.map_or_else(
        || {
            adapter.config_harness().map_or(
                zaino_harness::LoginMode::Private,
                zaino_harness::Harness::default_login_mode,
            )
        },
        |(_, mode)| mode,
    );
    let previous = previous.map(|(enabled, _)| enabled);
    let mut launch = PreparedLaunch {
        login_mode,
        orchestration: false,
        authorization: None,
        spec: adapter.launch_spec(cwd),
        metadata: Value::Null,
        system_prompt: None,
        native_program_env: None,
        mcp_servers: Vec::new(),
        role,
        effective_config: None,
        applied_policies: None,
        policy_rules_unenforced: None,
        secrets: None,
        credential_links: Vec::new(),
        new_dir: None,
    };
    let root = existing_config_dir(paths, root, resume)?;
    if let Some(harness) = adapter.config_harness() {
        let root = std::path::absolute(root.as_ref())?;
        let root = root.as_path();
        let (secrets, warnings) = load_secrets(paths)?;
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        let login = harness.resolve_login(&zaino_harness::LoginInputs {
            home: paths.home_dir(),
            root,
            secrets: &secrets,
            mode: login_mode,
        })?;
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
        let reuse_config = config_exists && login_mode != zaino_harness::LoginMode::Shared;
        let (plan, enabled) = if reuse_config {
            (
                harness.plan_session(
                    &zaino_harness::SessionInputs {
                        root,
                        role: launch.role.as_deref(),
                        generate: None,
                        allow: &|_| false,
                    },
                    &login,
                )?,
                previous.unwrap_or(false),
            )
        } else {
            generate_plan(
                &Generation {
                    paths,
                    root,
                    cwd,
                    secrets: &secrets,
                },
                &mut launch,
                harness,
                &login,
                previous,
            )?
        };
        install_plan(
            paths,
            root,
            &mut launch,
            plan,
            &Installation {
                config_exists,
                reuse_config,
                enabled,
                endpoint,
            },
        )?;
        launch.secrets = Some(secrets);
    }
    if let Some(harness) = adapter.config_harness()
        && let Some(env_var) = launch.native_program_env
        && let Some(program) = paths
            .programs()
            .resolve(harness, zaino_harness::ProgramPurpose::Native)
    {
        launch
            .spec
            .env
            .insert(env_var.to_owned(), program.command().display().to_string());
    }
    if let Some(program) = adapter.config_harness().and_then(|h| {
        paths
            .programs()
            .resolve(h, zaino_harness::ProgramPurpose::Acp)
    }) {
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

struct Generation<'a> {
    paths: &'a DaemonPaths,
    root: &'a Path,
    cwd: &'a Path,
    secrets: &'a zaino_config::SecretMap,
}

fn generate_plan(
    input: &Generation<'_>,
    launch: &mut PreparedLaunch,
    harness: zaino_harness::Harness,
    login: &zaino_harness::ResolvedLogin<'_>,
    previous: Option<bool>,
) -> anyhow::Result<(zaino_harness::SessionPlan, bool)> {
    let &Generation {
        paths,
        root,
        cwd,
        secrets,
    } = input;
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
    let enabled = previous
        .unwrap_or_else(|| role.is_some_and(zaino_config::RoleEntry::includes_orchestration));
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
        secrets,
        platform: TargetPlatform::current(),
    };
    let approvals = ApprovedCommands::read(paths)?;
    let refused = std::cell::RefCell::new(Vec::new());
    let plan = harness.plan_session(
        &zaino_harness::SessionInputs {
            root,
            role: launch.role.as_deref(),
            generate: Some(&ctx),
            allow: &|command| {
                if let Some(entry) = approvals.refusal(&command, secrets) {
                    refused.borrow_mut().push(entry);
                    return false;
                }
                true
            },
        },
        login,
    );
    if let Err(error @ SessionConfigError::Unapproved(_)) = &plan {
        record_refusals(paths, refused.into_inner()).map_err(|write| {
            anyhow::anyhow!("{error} Failed to record pending approvals: {write}")
        })?;
    }
    let files = plan?;
    launch.effective_config = Some(crate::status::session_config(
        paths,
        &machine,
        &store,
        &files,
        &crate::status::EffectiveConfigRequest {
            dir: cwd,
            harness,
            role: launch.role.as_deref(),
            machine_role: None,
            probe_project_mcp: false,
        },
    )?);
    Ok((files, enabled))
}

struct Installation {
    config_exists: bool,
    reuse_config: bool,
    enabled: bool,
    endpoint: std::net::SocketAddr,
}

fn install_plan(
    paths: &DaemonPaths,
    root: &Path,
    launch: &mut PreparedLaunch,
    plan: zaino_harness::SessionPlan,
    installation: &Installation,
) -> anyhow::Result<()> {
    let &Installation {
        config_exists,
        reuse_config,
        enabled,
        endpoint,
    } = installation;
    ensure!(plan.root.writable() == root, "invalid Session write root");
    let links = match plan.login {
        zaino_harness::LoginBinding::LinkedFiles(links) => links,
        zaino_harness::LoginBinding::SecretEnv(_) | zaino_harness::LoginBinding::NativeHome => {
            Vec::new()
        }
    };
    if config_exists {
        resume_credential_links(root, &links, launch)?;
    }
    let refresh = !plan.fresh_dirs.is_empty();
    if !reuse_config {
        launch.applied_policies = Some(plan.applied_policies);
        launch.policy_rules_unenforced = Some(plan.policy_rules_unenforced);
    }
    if !config_exists || refresh {
        if !config_exists {
            let parent = root.parent().context("missing Session config parent")?;
            create_config_with_parent(parent, root, create_config_dir)?;
            launch.new_dir = Some(NewConfigDir(Some(root.to_owned())));
        }
        prepare_fresh_dirs(root, plan.fresh_dirs)?;
        for link in links {
            launch
                .credential_links
                .push(RelayedLink::install(root, link)?);
        }
        if let Some(scripts) = plan.hook_scripts {
            for (path, contents) in scripts.into_approved_files() {
                install_hook_script(paths, &path, &contents).with_context(|| {
                    format!(
                        "failed to install approved hook script `{}`",
                        path.display()
                    )
                })?;
            }
        }
        write_plan_files(root, plan.files)?;
    }
    launch.orchestration = enabled;
    match plan.mcp {
        zaino_harness::McpInjection::JsonFile(native) => {
            launch.authorization =
                configure_server(root, &native, endpoint, enabled, config_exists && !refresh)?;
        }
        zaino_harness::McpInjection::AcpSession(acp_mcp) => {
            launch.mcp_servers = acp_mcp
                .servers
                .into_iter()
                .map(|server| server.payload)
                .collect();
            let auth = authorization()?;
            launch.mcp_servers.push(serde_json::json!({
                "type": "http",
                "name": acp_mcp.display_name,
                "url": format!("http://{endpoint}/display"),
                "headers": [{ "name": "Authorization", "value": auth.clone() }],
            }));
            if enabled {
                launch.mcp_servers.push(serde_json::json!({
                    "type": "http",
                    "name": acp_mcp.orchestration_name,
                    "url": format!("http://{endpoint}/mcp"),
                    "headers": [{ "name": "Authorization", "value": auth.clone() }],
                }));
            }
            launch.authorization = Some(auth);
        }
    }
    launch.spec = plan.launch;
    launch.metadata = plan.metadata;
    launch.system_prompt = plan.system_prompt;
    launch.native_program_env = plan.native_program_env;
    Ok(())
}

fn resume_credential_links(
    root: &Path,
    links: &[zaino_harness::CredentialLink],
    launch: &mut PreparedLaunch,
) -> anyhow::Result<()> {
    for link in links {
        let (link, repair) = RelayedLink::resume(root, link.clone())?;
        if repair == Repair::Discarded {
            tracing::info!(root = %root.display(), "dropped Session login copy left by a stopped Session");
        }
        launch.credential_links.push(link);
    }
    Ok(())
}

fn prepare_fresh_dirs(root: &Path, fresh_dirs: &[&str]) -> anyhow::Result<()> {
    for name in fresh_dirs {
        let path = root.join(name);
        match path.symlink_metadata() {
            Ok(meta) => {
                ensure!(meta.is_dir(), "invalid Session directory");
                std::fs::remove_dir_all(&path)?;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        create_private_dir_all(&path)?;
    }
    Ok(())
}

fn write_plan_files(
    root: &Path,
    files: Vec<zaino_harness::SessionConfigFile>,
) -> anyhow::Result<()> {
    for file in files {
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
            .with_context(|| format!("failed to write Session file `{}`", file.path.display()))?;
    }
    Ok(())
}

fn authorization() -> anyhow::Result<String> {
    use base64::Engine as _;
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot generate Session credential"))?;
    let auth = format!(
        "Bearer {}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    );
    Ok(auth)
}

fn configure_server(
    root: &Path,
    native: &zaino_harness::JsonMcp,
    endpoint: std::net::SocketAddr,
    orchestration: bool,
    resume: bool,
) -> anyhow::Result<Option<String>> {
    ensure!(
        Path::new(native.mcp_path)
            .components()
            .all(|c| matches!(c, Component::Normal(_))),
        "invalid MCP path"
    );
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
        Err(err) if err.kind() == ErrorKind::NotFound => serde_json::json!({(native.servers):{}}),
        Err(err) => return Err(err.into()),
    };
    let mut servers = &mut document;
    for key in native.servers.split('.') {
        ensure!(
            servers.is_object() || servers.is_null(),
            "invalid MCP document"
        );
        servers = &mut servers[key];
    }
    ensure!(
        servers.is_object() || servers.is_null(),
        "invalid MCP servers"
    );
    let existing_display = &servers["display"];
    let valid_existing_display = existing_display["url"]
        .as_str()
        .is_some_and(|s| s.starts_with("http://127.0.0.1:") && s.ends_with("/display"));
    ensure!(
        resume || existing_display.is_null(),
        "display MCP name already in use"
    );
    if resume && !existing_display.is_null() && !valid_existing_display {
        return Ok(None);
    }
    if orchestration {
        let existing_orch = &servers["orchestration"];
        if resume
            && !existing_orch.is_null()
            && !existing_orch["url"]
                .as_str()
                .is_some_and(|s| s.starts_with("http://127.0.0.1:") && s.ends_with("/mcp"))
        {
            return Ok(None);
        }
        ensure!(
            resume || existing_orch.is_null(),
            "orchestration MCP name already in use"
        );
    }
    let auth = authorization()?;
    servers["display"] = (native.http_server)(format!("http://{endpoint}/display"), auth.clone());
    if orchestration {
        servers["orchestration"] =
            (native.http_server)(format!("http://{endpoint}/mcp"), auth.clone());
    }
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

fn create_config_with_parent(
    parent: &Path,
    root: &Path,
    create_config: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let parent_existed = match std::fs::symlink_metadata(parent) {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    create_private_dir_all(parent)?;
    if let Err(error) = create_config(root) {
        if !parent_existed {
            remove_empty_session_dir(parent);
        }
        return Err(error);
    }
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
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::create_config_with_parent;
    use std::io;

    #[test]
    fn failed_create_config_dir_removes_new_empty_parent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = dir.path().join("sess-1");
        let root = parent.join("config");

        let err = create_config_with_parent(&parent, &root, |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .expect_err("expected failure");

        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!parent.exists(), "new empty sess-1 directory stayed behind");
    }

    #[test]
    fn failed_create_config_dir_keeps_existing_parent_with_content() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = dir.path().join("sess-1");
        let root = parent.join("config");
        let keep = parent.join("events.jsonl");
        std::fs::create_dir(&parent).expect("create parent");
        std::fs::write(&keep, b"existing").expect("write keep");

        let err = create_config_with_parent(&parent, &root, |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .expect_err("expected failure");

        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&keep).expect("read keep"), b"existing");
    }

    #[test]
    fn failed_create_config_dir_keeps_existing_empty_parent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = dir.path().join("sess-1");
        let root = parent.join("config");
        std::fs::create_dir(&parent).expect("create parent");

        let err = create_config_with_parent(&parent, &root, |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .expect_err("expected failure");

        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(parent.exists(), "existing empty parent was removed");
    }
}
