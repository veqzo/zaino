//! Daemon adapter for the shared atomic file replacement helper.

use std::path::Path;
use std::time::Duration;

use zaino_config::{
    FilePermissions, RetryClock, write_bytes_atomic as write_atomic,
    write_bytes_atomic_nofollow as write_atomic_nofollow,
    write_bytes_atomic_replacing as write_atomic_replacing,
};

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

pub(crate) fn write_bytes_atomic(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    write_atomic(path, contents, permissions, &SystemClock)
}

/// Atomically writes `contents` to `path` without following symlinks at the destination.
pub(crate) fn write_bytes_atomic_nofollow(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    write_atomic_nofollow(path, contents, permissions, &SystemClock)
}

/// Atomically writes `contents` to `path`, replacing a symbolic link at `path` itself.
pub(crate) fn write_bytes_atomic_replacing(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    write_atomic_replacing(path, contents, permissions, &SystemClock)
}

struct SystemClock;

impl RetryClock for SystemClock {
    fn sleep(&self, duration: Duration) {
        sleep_without_blocking_async_worker(duration);
    }
}

/// Sleeps for `duration`. On the Daemon's multi-thread runtime, hands the worker's
/// tasks to another thread before blocking, so retries do not stall async work.
fn sleep_without_blocking_async_worker(duration: Duration) {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| std::thread::sleep(duration));
        }
        _ => std::thread::sleep(duration),
    }
}

#[cfg(all(windows, feature = "test-support"))]
pub(crate) fn probe_windows_staging_file<F>(parent: &Path, probe: F) -> std::io::Result<()>
where
    F: FnOnce(&Path),
{
    zaino_config::probe_windows_staging_file(parent, probe)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use zaino_config::RetryClock as _;

    use super::{SystemClock, sleep_without_blocking_async_worker};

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
