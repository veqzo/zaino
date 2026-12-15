//! Materializes a Harness plan in private Daemon data before ACP starts.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use zaino_config::load_store;
use zaino_harness::{
    CredentialLink, FilePermissions, GenerationContext, SessionAdapter, TargetPlatform,
    apply_json_patch,
};

use crate::generate::approval::ApprovedCommands;
use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::generate::execute::install_hook_script;
use crate::generate::prepare::load_secrets;
use crate::identity::{read_env_machine, resolve_machine_identity};
use crate::paths::{
    DaemonPaths, create_private_dir_all, is_strictly_within, paths_lexically_equal,
};

pub(super) fn path(paths: &DaemonPaths, id: &str) -> io::Result<PathBuf> {
    let valid = id
        .strip_prefix("sess-")
        .is_some_and(|seq| !seq.is_empty() && seq.bytes().all(|byte| byte.is_ascii_digit()));
    if !valid {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid Session ID",
        ));
    }
    Ok(std::path::absolute(paths.data_dir())?
        .join("session-configs")
        .join(id))
}

/// Removes a newly created config if preparation or ACP start fails or is cancelled.
pub(super) struct UncommittedConfig(Option<PathBuf>);

impl UncommittedConfig {
    pub(super) fn commit(mut self) {
        self.0 = None;
    }
}

impl Drop for UncommittedConfig {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take()
            && let Err(error) = remove(&dir)
        {
            tracing::warn!(%error, "failed to remove uncommitted Session config");
        }
    }
}

pub(super) fn remove(dir: &Path) -> io::Result<()> {
    let parent = dir
        .parent()
        .ok_or_else(|| io::Error::other("missing Session config parent"))?;
    match fs::symlink_metadata(parent) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(io::Error::other("invalid Session config parent")),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn prepare(
    paths: &DaemonPaths,
    adapter: SessionAdapter,
    dir: &Path,
    role: Option<&str>,
    resume: bool,
) -> anyhow::Result<UncommittedConfig> {
    let store_dir = paths.store_root().as_path().canonicalize()?;
    let data_dir = paths.data_dir().canonicalize()?;
    ensure!(
        !paths_lexically_equal(&data_dir, &store_dir) && !is_strictly_within(&data_dir, &store_dir),
        "Session config requires a data directory outside the Store"
    );
    let parent = dir.parent().context("missing Session config parent")?;
    match fs::symlink_metadata(parent) {
        Ok(meta) => ensure!(meta.is_dir(), "invalid Session config parent"),
        Err(err) if err.kind() == ErrorKind::NotFound => create_private_dir_all(parent)?,
        Err(err) => return Err(err.into()),
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) if resume && meta.is_dir() => return Ok(UncommittedConfig(None)),
        Ok(_) => bail!("Session config path already exists"),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }

    let store = load_store(paths.store_root())?;
    let role = role
        .filter(|role| *role != "Default")
        .map(|id| {
            store
                .structured
                .resolve_role(id)
                .with_context(|| format!("unknown Role `{id}`"))
        })
        .transpose()?;
    let env_machine = read_env_machine()?;
    let machine = resolve_machine_identity(paths, env_machine.as_deref())?.name;
    let (secrets, warnings) = load_secrets(paths)?;
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    let native_paths = paths.native_override_paths();
    let hook_script_dir = paths.data_dir().join("approved-hook-scripts");
    let ctx = GenerationContext {
        store: &store,
        store_root: paths.store_root(),
        hook_script_dir: Some(&hook_script_dir),
        machine: &machine,
        role,
        home_dir: paths.home_dir(),
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::current(),
    };
    let approved = ApprovedCommands::read(paths)?;
    let mut pending = BTreeSet::new();
    let plan = (adapter.plan)(&ctx, dir, &mut |command| {
        if approved.contains(&command) {
            return true;
        }
        pending.insert(command.store_path.to_owned());
        false
    })?;
    if !pending.is_empty() {
        bail!(
            "Session config needs Machine approval for {}. Run generate to review these commands.",
            pending.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    let generation = plan.generation;
    if let Some(error) = generation.entry_errors.first() {
        bail!("{}: {}", error.store_path, error.source);
    }
    for warning in generation.warnings {
        tracing::warn!("{warning}");
    }

    create_config_dir(dir)?;
    let cleanup = UncommittedConfig(Some(dir.to_path_buf()));
    for link in plan.credential_links {
        install_link(dir, &link)?;
    }
    for (path, bytes) in generation
        .hook_scripts
        .into_iter()
        .flat_map(zaino_harness::HookScriptSnapshot::into_approved_files)
    {
        install_hook_script(paths, &path, &bytes)?;
    }
    for file in generation.files {
        write_private(dir, &file.target_path, &file.contents)?;
    }
    for patch in generation.json_patches {
        let merged = apply_json_patch(None, &patch, None, &BTreeSet::new())?;
        write_private(dir, &patch.target_path, &merged.bytes)?;
    }
    Ok(cleanup)
}

fn create_config_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(dir)
    }
}

fn prepare_parent(dir: &Path, target: &Path) -> anyhow::Result<()> {
    ensure!(
        is_strictly_within(target, dir),
        "Session output is outside its config directory"
    );
    create_private_dir_all(target.parent().context("missing Session output parent")?)?;
    Ok(())
}

fn write_private(dir: &Path, target: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    prepare_parent(dir, target)?;
    write_bytes_atomic_nofollow(target, bytes, FilePermissions::UserOnly)?;
    Ok(())
}

fn install_link(dir: &Path, link: &CredentialLink) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let source = &link.source;
        let meta = fs::metadata(source)
            .with_context(|| format!("cannot access native login file `{}`", source.display()))?;
        let shared = meta.permissions().mode() & 0o077 != 0;
        ensure!(
            meta.is_file() && !shared,
            "native login file `{}` must be a regular file with user-only permissions",
            source.display()
        );
        prepare_parent(dir, &link.destination)?;
        symlink(std::path::absolute(source)?, &link.destination)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, link);
        bail!("native credential links are unsupported on this platform")
    }
}
