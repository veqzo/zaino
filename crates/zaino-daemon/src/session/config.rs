//! Materializes an adapter's private Session plan and keeps failed starts off disk.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, ensure};
use serde_json::Value;
use zaino_config::{SecretMap, load_store};
use zaino_harness::{AcpLaunchSpec, FilePermissions, GenerationContext, TargetPlatform};

use crate::generate::approval::ApprovedCommands;
use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::generate::{install_hook_script, load_secrets};
use crate::identity::{read_env_machine, resolve_machine_identity, resolve_machine_role};
use crate::paths::{
    DaemonPaths, create_private_dir_all, is_strictly_within, paths_lexically_equal,
};

use super::adapter::SessionHarnessAdapter;

pub(super) struct PreparedLaunch {
    pub(super) spec: AcpLaunchSpec,
    pub(super) metadata: Value,
    pub(super) role: Option<String>,
    pub(super) secrets: Option<SecretMap>,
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
        if let Some(path) = self.0.take()
            && let Err(error) = remove_config(&path)
        {
            tracing::warn!(%error, path = %path.display(), "failed to remove Session config after start failure");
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
    resume: bool,
) -> anyhow::Result<PreparedLaunch> {
    let mut launch = PreparedLaunch {
        spec: adapter.launch_spec(cwd),
        metadata: Value::Null,
        role,
        secrets: None,
        new_dir: None,
    };
    if let Some(harness) = adapter.config_harness()
        && let Some(native_launch) = harness.session_config_launch(root)
    {
        let (secrets, _) = load_secrets(paths)?;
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
            let files = harness
                .plan_session_config(&ctx, root, &mut |command| approvals.contains(&command))?
                .context("missing Session config plan")?;
            create_config_dir(root)?;
            launch.new_dir = Some(NewConfigDir(Some(root.to_owned())));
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
    for component in relative
        .parent()
        .context("missing Session config parent")?
        .components()
    {
        let Component::Normal(name) = component else {
            anyhow::bail!("invalid Session config parent");
        };
        parent.push(name);
        match std::fs::symlink_metadata(&parent) {
            Ok(meta) => ensure!(
                meta.is_dir()
                    && !meta.file_type().is_symlink()
                    && paths_lexically_equal(&parent.canonicalize()?, &parent),
                "invalid Session config parent"
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => create_private_dir_all(&parent)?,
            Err(error) => return Err(error.into()),
        }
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
