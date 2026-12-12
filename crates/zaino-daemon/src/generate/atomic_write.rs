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
    let mut tmp = builder.tempfile_in(parent)?;
    #[cfg(windows)]
    if permissions == FilePermissions::UserOnly {
        restrict_windows_acl(tmp.path())?;
    }
    #[cfg(not(any(unix, windows)))]
    let _ = permissions;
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

#[cfg(windows)]
fn restrict_windows_acl(path: &Path) -> std::io::Result<()> {
    use std::sync::OnceLock;

    static USER_GRANT: OnceLock<String> = OnceLock::new();
    if USER_GRANT.get().is_none() {
        let output = run_windows_acl_tool("whoami.exe", ["/user", "/fo", "csv", "/nh"])?;
        // The last field is the SID. The account name may contain non-UTF-8 bytes.
        let sid = output
            .rsplit(|byte| *byte == b',')
            .next()
            .unwrap_or_default();
        let sid = std::str::from_utf8(sid).map_err(std::io::Error::other)?;
        let sid = sid.trim().trim_matches('"');
        let valid = sid.strip_prefix("S-1-").is_some_and(|suffix| {
            suffix.split('-').all(|segment| {
                !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit())
            })
        });
        if !valid {
            return Err(std::io::Error::other(
                "could not identify the Windows user SID",
            ));
        }
        let _already_initialized = USER_GRANT.set(format!("*{sid}:F"));
    }
    let grant = USER_GRANT
        .get()
        .ok_or_else(|| std::io::Error::other("missing Windows user SID"))?;

    // Apply permissions while the staging file is empty. Reset clears any explicit
    // entries from the default process DACL. Then remove all inherited ACEs.
    run_windows_acl_tool(
        "icacls.exe",
        [path.as_os_str(), "/reset".as_ref(), "/q".as_ref()],
    )?;
    run_windows_acl_tool(
        "icacls.exe",
        [
            path.as_os_str(),
            "/grant:r".as_ref(),
            grant.as_ref(),
            "/inheritance:r".as_ref(),
            "/q".as_ref(),
        ],
    )?;
    Ok(())
}

#[cfg(windows)]
fn run_windows_acl_tool(
    program: &str,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> std::io::Result<Vec<u8>> {
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| std::io::Error::other("missing SystemRoot"))?;
    let executable = PathBuf::from(root).join("System32").join(program);
    let mut child = Command::new(executable)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let error = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(child.wait_with_output()?.stdout),
            Ok(Some(status)) => {
                return Err(std::io::Error::other(format!(
                    "{program} failed ({status})"
                )));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                break std::io::Error::new(ErrorKind::TimedOut, format!("{program} timed out"));
            }
            Err(error) => break error,
        }
    };
    if let Err(kill_error) = child.kill() {
        tracing::debug!(%kill_error, program, "failed to stop Windows ACL tool");
    }
    if let Err(wait_error) = child.wait() {
        tracing::debug!(%wait_error, program, "failed to reap Windows ACL tool");
    }
    Err(error)
}
