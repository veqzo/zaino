use std::path::{Path, PathBuf};

use zaino_config::{PackageManifest, StoreRoot};

use super::{manifest_file_path, sync_third_party_notices};

/// Removes skill directories written before a failed add.
pub(super) fn rollback_written(written_dirs: &[PathBuf]) {
    for dir in written_dirs {
        rollback_dir(dir);
    }
}

pub(super) fn rollback_dir(dir: &Path) {
    log_rollback_err(
        std::fs::remove_dir_all(dir),
        dir,
        "add rollback remove failed",
    );
}

fn log_rollback_err(result: std::io::Result<()>, path: &Path, message: &str) {
    if let Err(err) = result {
        tracing::debug!(?err, path = %path.display(), "{message}");
    }
}

/// Removes everything `add_package` wrote after a failure past the first write.
pub(super) fn rollback_add(
    store_root: &StoreRoot,
    manifest: &PackageManifest,
    written_dirs: &[PathBuf],
) {
    rollback_written(written_dirs);
    let manifest_path = manifest_file_path(store_root, &manifest.name);
    log_rollback_err(
        std::fs::remove_file(&manifest_path),
        &manifest_path,
        "add rollback manifest remove failed",
    );
    let patches_dir = store_root
        .as_path()
        .join("packages")
        .join(manifest.name.as_str());
    log_rollback_err(
        std::fs::remove_dir_all(&patches_dir),
        &patches_dir,
        "add rollback patches remove failed",
    );
    if let Err(err) = sync_third_party_notices(store_root) {
        tracing::debug!(?err, "add rollback notices refresh failed");
    }
}
