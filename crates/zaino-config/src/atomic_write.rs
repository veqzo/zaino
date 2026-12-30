//! Atomic filesystem replacement shared by the Client and the Daemon.
//!
//! Each replacement writes a random temporary file in the target folder, syncs it, and
//! replaces the target with the Windows retry from #363.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Filesystem permission policy applied when writing a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilePermissions {
    /// Standard OS permissions (`0644` / umask default), preserving an existing file's mode on Unix.
    #[default]
    Default,
    /// User-only read/write permissions (`0600` on Unix) when `${VAR}` values were substituted.
    UserOnly,
}

/// Wait strategy used when the Windows replace retry waits for a transient sharing error.
pub trait RetryClock {
    /// Sleeps for `duration`.
    fn sleep(&self, duration: Duration);
}

fn resolve_atomic_write_target(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path),
        Ok(_) => Ok(path.to_path_buf()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(err) => Err(err),
    }
}

/// Atomically writes `contents` to `path`, following a symlink at `path`.
pub fn write_bytes_atomic<C: RetryClock>(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
    clock: &C,
) -> std::io::Result<()> {
    let target = resolve_atomic_write_target(path)?;
    write_bytes_atomic_inner(&target, contents, permissions, clock)
}

/// Atomically writes `contents` to `path` without following symlinks at the destination.
pub fn write_bytes_atomic_nofollow<C: RetryClock>(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
    clock: &C,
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
    write_bytes_atomic_inner(path, contents, permissions, clock)
}

/// Atomically writes `contents` to `path`, replacing a symbolic link at `path` itself.
pub fn write_bytes_atomic_replacing<C: RetryClock>(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
    clock: &C,
) -> std::io::Result<()> {
    write_bytes_atomic_inner(path, contents, permissions, clock)
}

fn write_bytes_atomic_inner<C: RetryClock>(
    target: &Path,
    contents: &[u8],
    permissions: FilePermissions,
    clock: &C,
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
    #[cfg(windows)]
    if permissions == FilePermissions::UserOnly {
        return write_windows_user_only(&builder, parent, target, contents, clock);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (permissions, clock);
    let mut tmp = builder.tempfile_in(parent)?;
    tmp.as_file_mut().write_all(contents)?;
    tmp.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(mode) = preserve_mode {
        use std::os::unix::fs::PermissionsExt as _;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    persist_named_tempfile(tmp, target, clock)?;
    Ok(())
}

/// Replaces `target` with the streamed `tmp` file, retrying transient Windows sharing errors.
#[expect(
    clippy::disallowed_methods,
    reason = "Shared atomic file replacement helper"
)]
fn persist_named_tempfile<C: RetryClock>(
    tmp: tempfile::NamedTempFile,
    target: &Path,
    clock: &C,
) -> std::io::Result<()> {
    let mut tmp = Some(tmp);
    run_replace(
        move || {
            let file = tmp
                .take()
                .ok_or_else(|| std::io::Error::other("replace operation ran after success"))?;
            match file.persist(target) {
                Ok(_) => Ok(()),
                Err(error) => {
                    tmp = Some(error.file);
                    Err(error.error)
                }
            }
        },
        clock,
    )
}

/// Replaces `target` with the staged `temp_path`, retrying transient Windows sharing errors.
#[cfg(windows)]
#[expect(
    clippy::disallowed_methods,
    reason = "Shared atomic file replacement helper"
)]
fn persist_temp_path<C: RetryClock>(
    temp_path: tempfile::TempPath,
    target: &Path,
    clock: &C,
) -> std::io::Result<()> {
    let mut temp_path = Some(temp_path);
    run_replace(
        move || {
            let path = temp_path
                .take()
                .ok_or_else(|| std::io::Error::other("replace operation ran after success"))?;
            match path.persist(target) {
                Ok(()) => Ok(()),
                Err(error) => {
                    temp_path = Some(error.path);
                    Err(error.error)
                }
            }
        },
        clock,
    )
}

#[cfg(windows)]
fn run_replace<F, C>(replace: F, clock: &C) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    C: RetryClock + ?Sized,
{
    retry_replace(replace, clock)
}

#[cfg(not(windows))]
fn run_replace<F, C>(mut replace: F, _clock: &C) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    C: RetryClock + ?Sized,
{
    replace()
}

/// Windows reports access denied (5), sharing violation (32) and lock violation (33)
/// when another process holds the target or blocks deletion for a short time.
#[cfg(any(windows, test))]
const REPLACE_RETRY_BUDGET: Duration = Duration::from_secs(1);
#[cfg(any(windows, test))]
const REPLACE_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(10);
#[cfg(any(windows, test))]
const REPLACE_RETRY_MAX_DELAY: Duration = Duration::from_millis(100);

#[cfg(any(windows, test))]
fn retry_replace<F, C>(mut replace: F, clock: &C) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    C: RetryClock + ?Sized,
{
    let mut remaining = REPLACE_RETRY_BUDGET;
    let mut delay = REPLACE_RETRY_INITIAL_DELAY;
    loop {
        match replace() {
            Ok(()) => return Ok(()),
            Err(error) if !is_transient_replace_error(&error) || remaining.is_zero() => {
                return Err(error);
            }
            Err(_) => {
                let wait = delay.min(remaining);
                clock.sleep(wait);
                remaining -= wait;
                delay = (delay * 2).min(REPLACE_RETRY_MAX_DELAY);
            }
        }
    }
}

#[cfg(any(windows, test))]
fn is_transient_replace_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Creates the staging file for a user-only Windows write.
///
/// `share_mode(0)` denies read, write and delete access to every other handle
/// while the file still inherits the parent DACL. Windows only checks access
/// when a handle is opened, so a handle opened in the gap before the ACL is
/// restricted would keep read access to the secret bytes written afterwards.
/// The handle still permits `WRITE_DAC` and `READ_CONTROL`, which the `icacls`
/// step needs.
#[cfg(windows)]
fn create_exclusive_staging_file(
    builder: &tempfile::Builder,
    parent: &Path,
) -> std::io::Result<tempfile::NamedTempFile> {
    use std::os::windows::fs::OpenOptionsExt as _;

    builder.make_in(parent, |path| {
        std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
    })
}

#[cfg(windows)]
fn write_windows_user_only<C: RetryClock>(
    builder: &tempfile::Builder,
    parent: &Path,
    target: &Path,
    contents: &[u8],
    clock: &C,
) -> std::io::Result<()> {
    use std::io::Write as _;

    let tmp = create_exclusive_staging_file(builder, parent)?;
    if let Err(error) = restrict_windows_acl(tmp.path()) {
        // The exclusive handle blocks deletion, so close it before cleanup.
        if let Err(cleanup_error) = tmp.into_temp_path().close() {
            tracing::debug!(%cleanup_error, "failed to remove Windows staging file");
        }
        return Err(error);
    }
    // The user-only ACL now protects the file. Close the exclusive handle and
    // reopen with delete sharing so the final rename can replace the target.
    let temp_path = tmp.into_temp_path();
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&temp_path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    persist_temp_path(temp_path, target, clock)?;
    Ok(())
}

/// Test-only seam that creates the staging file for a user-only Windows write.
#[cfg(all(windows, feature = "test-support"))]
pub fn probe_windows_staging_file<F>(parent: &Path, probe: F) -> std::io::Result<()>
where
    F: FnOnce(&Path),
{
    let mut builder = tempfile::Builder::new();
    builder.prefix(".zaino-tmp-");
    let tmp = create_exclusive_staging_file(&builder, parent)?;
    probe(tmp.path());
    tmp.into_temp_path().close()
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
struct AclBackoff(Duration);

#[cfg(windows)]
impl Default for AclBackoff {
    fn default() -> Self {
        Self(Duration::from_millis(1))
    }
}

#[cfg(windows)]
impl AclBackoff {
    fn next_delay(&mut self) -> Duration {
        let delay = self.0;
        self.0 = (delay * 2).min(Duration::from_millis(100));
        delay
    }
}

#[cfg(windows)]
#[expect(clippy::disallowed_methods, reason = "File replacement timeout")]
fn run_windows_acl_tool(
    program: &str,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const TIMEOUT: Duration = Duration::from_secs(10);
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| std::io::Error::other("missing SystemRoot"))?;
    let executable = PathBuf::from(root).join("System32").join(program);
    let mut child = Command::new(executable)
        .env_remove("ZAINO_RELAY_TOKEN")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + TIMEOUT;
    let mut pipe = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("missing ACL tool stdout"))?;
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        drop(sender.send(pipe.read_to_end(&mut bytes).map(|_| bytes)));
    });
    let timed_out = || std::io::Error::new(ErrorKind::TimedOut, format!("{program} timed out"));
    let mut backoff = AclBackoff::default();
    let error = match output.recv_timeout(TIMEOUT) {
        Ok(Ok(bytes)) => loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(bytes),
                Ok(Some(status)) => {
                    return Err(std::io::Error::other(format!(
                        "{program} failed ({status})"
                    )));
                }
                Ok(None) if Instant::now() < deadline => std::thread::sleep(backoff.next_delay()),
                Ok(None) => break timed_out(),
                Err(error) => break error,
            }
        },
        Ok(Err(error)) => error,
        Err(_) => timed_out(),
    };
    if let Err(kill_error) = child.kill() {
        tracing::debug!(%kill_error, program, "failed to stop Windows ACL tool");
    }
    if let Err(wait_error) = child.wait() {
        tracing::debug!(%wait_error, program, "failed to reap Windows ACL tool");
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Duration;

    use super::*;

    struct FakeClock {
        waits: RefCell<Vec<Duration>>,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                waits: RefCell::new(Vec::new()),
            }
        }

        fn total(&self) -> Duration {
            self.waits.borrow().iter().copied().sum()
        }
    }

    impl RetryClock for FakeClock {
        fn sleep(&self, duration: Duration) {
            self.waits.borrow_mut().push(duration);
        }
    }

    #[test]
    fn retry_replace_succeeds_on_third_try() {
        let codes = [Some(5), Some(32), None];
        let mut attempts = 0;
        let clock = FakeClock::new();
        let result = retry_replace(
            || {
                let code = codes[attempts];
                attempts += 1;
                match code {
                    Some(code) => Err(std::io::Error::from_raw_os_error(code)),
                    None => Ok(()),
                }
            },
            &clock,
        );
        assert!(result.is_ok());
        assert_eq!(attempts, 3);
        assert_eq!(clock.waits.borrow().len(), 2);
    }

    #[test]
    fn retry_replace_stops_at_time_limit_with_last_error() {
        let codes = [5, 32, 33];
        let mut attempts = 0;
        let mut last_code = None;
        let clock = FakeClock::new();
        let error = retry_replace(
            || {
                let code = codes[attempts % codes.len()];
                attempts += 1;
                last_code = Some(code);
                Err(std::io::Error::from_raw_os_error(code))
            },
            &clock,
        )
        .expect_err("endless transient errors must fail");
        assert_eq!(error.raw_os_error(), last_code);
        assert_eq!(clock.total(), REPLACE_RETRY_BUDGET);
        assert!(attempts >= 3);
        assert!(clock.waits.borrow().iter().all(|wait| !wait.is_zero()));
    }

    #[test]
    fn retry_replace_fails_at_once_for_other_error() {
        let mut attempts = 0;
        let clock = FakeClock::new();
        let error = retry_replace(
            || {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(2))
            },
            &clock,
        )
        .expect_err("non-transient error must fail");
        assert_eq!(attempts, 1);
        assert!(clock.waits.borrow().is_empty());
        assert_eq!(error.raw_os_error(), Some(2));
    }

    #[cfg(not(windows))]
    #[test]
    fn run_replace_does_not_retry_on_other_systems() {
        let mut attempts = 0;
        let clock = FakeClock::new();
        let error = run_replace(
            || {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(32))
            },
            &clock,
        )
        .expect_err("a non-Windows host must fail at once");
        assert_eq!(attempts, 1);
        assert_eq!(error.raw_os_error(), Some(32));
        assert!(clock.waits.borrow().is_empty());
    }
}
