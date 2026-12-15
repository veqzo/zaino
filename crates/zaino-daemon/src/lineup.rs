//! Machine-local active Lineup setting. Definitions remain in the Store.

use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use zaino_harness::FilePermissions;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::paths::{DaemonPaths, create_private_dir_all, ensure_outside_store};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ActiveLineup {
    id: String,
}

fn path(paths: &DaemonPaths) -> PathBuf {
    paths.config_dir().join("active-lineup.toml")
}

pub(crate) fn read_active(paths: &DaemonPaths) -> anyhow::Result<Option<String>> {
    let path = path(paths);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        meta.is_file(),
        "active Lineup setting must be a regular file"
    );
    let file = std::fs::File::open(path)?;
    let raw =
        zaino_config::read_bounded(file, 8192)?.context("active Lineup setting is too large")?;
    let parsed = std::str::from_utf8(&raw)
        .ok()
        .and_then(|raw| toml::from_str::<ActiveLineup>(raw).ok())
        .context("invalid active Lineup setting")?;
    Ok(Some(parsed.id))
}

pub(crate) fn save_active(paths: &DaemonPaths, id: String) -> anyhow::Result<()> {
    ensure_outside_store("config", paths.config_dir(), paths.store_root().as_path())?;
    create_private_dir_all(paths.config_dir())?;
    let contents = toml::to_string(&ActiveLineup { id })?;
    write_bytes_atomic_nofollow(&path(paths), contents.as_bytes(), FilePermissions::UserOnly)?;
    Ok(())
}

pub(crate) struct Selection {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) assignment: zaino_config::LineupRoleAssignment,
}

pub(crate) fn select(
    paths: &DaemonPaths,
    role: Option<String>,
    env_role: Option<&str>,
) -> anyhow::Result<Option<Selection>> {
    let Some(id) = read_active(paths)? else {
        return Ok(None);
    };
    let role = match role {
        Some(role) => role,
        None => crate::identity::resolve_machine_role(paths, env_role)?
            .map_or_else(|| "Default".to_owned(), |role| role.id),
    };
    let lineups = zaino_config::load_lineups(paths.store_root())?;
    let lineup = lineups
        .into_iter()
        .find(|lineup| lineup.id == id)
        .with_context(|| format!("active Lineup `{id}` is missing from the Store"))?;
    let assignment = lineup
        .roles
        .get(&role)
        .with_context(|| format!("active Lineup `{id}` has no assignment for Role `{role}`"))?
        .clone();
    Ok(Some(Selection {
        id,
        role,
        assignment,
    }))
}
