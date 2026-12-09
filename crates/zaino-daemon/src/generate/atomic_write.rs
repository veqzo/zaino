//! Atomic filesystem writes that preserve Unix permissions and symlink destinations.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use zaino_harness::FilePermissions;

use super::GenerateError;

pub(super) fn write_native_atomic(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> Result<(), GenerateError> {
    write_bytes_atomic(path, contents, permissions).map_err(|source| {
        GenerateError::WriteNativeFile {
            path: path.to_path_buf(),
            source,
        }
    })
}

fn resolve_atomic_write_target(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path),
        Ok(_) => Ok(path.to_path_buf()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(err) => Err(err),
    }
}

pub(crate) fn write_bytes_atomic(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    let target = resolve_atomic_write_target(path)?;
    write_bytes_atomic_inner(&target, contents, permissions)
}

/// Atomically writes `contents` to `path` without following symlinks at the destination.
pub(crate) fn write_bytes_atomic_nofollow(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("refusing to write through symlink `{}`", path.display()),
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    write_bytes_atomic_inner(path, contents, permissions)
}

fn write_bytes_atomic_inner(
    target: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    use std::io::Write as _;

    let parent = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        Some(_) => Path::new("."),
        None => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "target path has no parent directory",
            ));
        }
    };

    #[cfg(unix)]
    let (create_mode, preserve_mode) = {
        use std::os::unix::fs::PermissionsExt as _;

        let existing_mode = match std::fs::symlink_metadata(target) {
            Ok(meta) => Some(meta.permissions().mode() & 0o777),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        match (permissions, existing_mode) {
            (FilePermissions::UserOnly, _) => (0o600, None),
            // Keep temp file 0600 while writing, then restore existing mode via fchmod before rename.
            (FilePermissions::Default, Some(mode)) => (0o600, Some(mode)),
            (FilePermissions::Default, None) => (0o666, None),
        }
    };

    let mut builder = tempfile::Builder::new();
    builder.prefix(".zaino-tmp-");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(create_mode));
    }
    #[cfg(not(unix))]
    match permissions {
        FilePermissions::Default | FilePermissions::UserOnly => {}
    }

    let mut tmp = builder.tempfile_in(parent)?;
    tmp.as_file_mut().write_all(contents)?;
    tmp.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(mode) = preserve_mode {
        use std::os::unix::fs::PermissionsExt as _;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    tmp.persist(target).map_err(|err| err.error)?;
    Ok(())
}
