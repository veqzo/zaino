//! Exclusive lock-file handles for Machine-local Daemon state.

use std::fs::File;
use std::path::Path;

use crate::paths::create_private_dir_all;

/// Opens (or creates) the lock file at `path` without truncating it.
///
/// Creates the parent directory with private permissions first. The file stays
/// in place after the lock is released, so every process locks the same file.
/// The caller keeps the returned handle open while its lock protects the data.
/// The file holds no secret, so it keeps the default permissions.
pub(crate) fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    create_private_dir_all(parent)?;
    File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}
