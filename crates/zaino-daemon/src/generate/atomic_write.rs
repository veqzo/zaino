//! Atomic filesystem writes that preserve Unix permissions and symlink destinations.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
use std::time::Duration;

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
    #[cfg(windows)]
    if permissions == FilePermissions::UserOnly {
        return write_windows_user_only(&builder, parent, target, contents);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = permissions;
    let mut tmp = builder.tempfile_in(parent)?;
    tmp.as_file_mut().write_all(contents)?;
    tmp.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(mode) = preserve_mode {
        use std::os::unix::fs::PermissionsExt as _;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    persist_named_tempfile(tmp, target)?;
    Ok(())
}

/// Replaces `target` with the streamed `tmp` file, retrying transient Windows sharing errors.
fn persist_named_tempfile(tmp: tempfile::NamedTempFile, target: &Path) -> std::io::Result<()> {
    let mut tmp = Some(tmp);
    run_replace(move || {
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
    })
}

/// Replaces `target` with the staged `temp_path`, retrying transient Windows sharing errors.
#[cfg(windows)]
fn persist_temp_path(temp_path: tempfile::TempPath, target: &Path) -> std::io::Result<()> {
    let mut temp_path = Some(temp_path);
    run_replace(move || {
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
    })
}

fn run_replace<F>(replace: F) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    #[cfg(windows)]
    {
        retry_replace(replace, &SystemClock)
    }
    #[cfg(not(windows))]
    {
        let mut replace = replace;
        replace()
    }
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
trait RetryClock {
    fn sleep(&self, duration: Duration);
}

#[cfg(any(windows, test))]
struct SystemClock;

#[cfg(any(windows, test))]
impl RetryClock for SystemClock {
    fn sleep(&self, duration: Duration) {
        sleep_without_blocking_async_worker(duration);
    }
}

/// Sleeps for `duration`. On the Daemon's multi-thread runtime, hands the worker's
/// tasks to another thread before blocking, so retries do not stall async work.
#[cfg(any(windows, test))]
fn sleep_without_blocking_async_worker(duration: Duration) {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| std::thread::sleep(duration));
        }
        _ => std::thread::sleep(duration),
    }
}

#[cfg(any(windows, test))]
fn retry_replace<F, C>(mut replace: F, clock: &C) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    C: RetryClock,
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
fn write_windows_user_only(
    builder: &tempfile::Builder,
    parent: &Path,
    target: &Path,
    contents: &[u8],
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
    persist_temp_path(temp_path, target)?;
    Ok(())
}

#[cfg(all(windows, feature = "test-support"))]
pub(crate) fn probe_windows_staging_file<F>(parent: &Path, probe: F) -> std::io::Result<()>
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
    let mut backoff = crate::wake::ExitBackoff::default();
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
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
        let error = run_replace(|| {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(32))
        })
        .expect_err("a non-Windows host must fail at once");
        assert_eq!(attempts, 1);
        assert_eq!(error.raw_os_error(), Some(32));
    }

    #[test]
    fn replace_wait_does_not_block_async_worker() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let finished = Arc::new(AtomicBool::new(false));
        let finished_in_task = Arc::clone(&finished);
        let overlapped = runtime.block_on(async move {
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                if started_tx.send(()).is_err() {
                    return;
                }
                let clock = SystemClock;
                clock.sleep(Duration::from_millis(300));
                finished_in_task.store(true, Ordering::Release);
            });
            started_rx.await.expect("waiter signals start");
            tokio::time::sleep(Duration::from_millis(20)).await;
            let overlapped = !finished.load(Ordering::Acquire);
            task.await.expect("wait task finishes");
            overlapped
        });
        assert!(overlapped, "the retry wait must let other async tasks run");
    }

    #[test]
    fn replace_wait_runs_on_the_blocking_pool() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build runtime");
        runtime
            .block_on(async {
                tokio::task::spawn_blocking(|| {
                    sleep_without_blocking_async_worker(Duration::ZERO);
                })
                .await
            })
            .expect("blocking wait must not panic");
    }
}
