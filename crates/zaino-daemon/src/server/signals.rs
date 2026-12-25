//! Process shutdown signals for `zaino-daemon serve`.

use tokio_util::sync::CancellationToken;

/// Requests shutdown on the first termination signal and keeps the signal
/// handlers installed while cleanup runs.
///
/// On Unix this handles SIGINT, SIGTERM and SIGHUP. A second signal during
/// cleanup is drained instead of reaching the default action, so it cannot
/// skip the shutdown work.
#[cfg(unix)]
pub(super) async fn shutdown_signal(shutdown: CancellationToken) {
    use tokio::signal::unix::{Signal, SignalKind, signal};

    async fn next(signal: &mut Option<Signal>) -> Option<()> {
        match signal {
            Some(signal) => signal.recv().await,
            None => std::future::pending().await,
        }
    }

    fn install(kind: SignalKind, name: &str) -> Option<Signal> {
        match signal(kind) {
            Ok(signal) => Some(signal),
            Err(err) => {
                tracing::warn!(?err, signal = name, "failed to listen for shutdown signal");
                None
            }
        }
    }

    let mut interrupt = install(SignalKind::interrupt(), "SIGINT");
    let mut terminate = install(SignalKind::terminate(), "SIGTERM");
    let mut hangup = install(SignalKind::hangup(), "SIGHUP");
    let mut waiting = true;
    loop {
        let name = tokio::select! {
            Some(()) = next(&mut interrupt) => "SIGINT",
            Some(()) = next(&mut terminate) => "SIGTERM",
            Some(()) = next(&mut hangup) => "SIGHUP",
            else => return,
        };
        if waiting {
            waiting = false;
            tracing::info!(signal = name, "shutdown signal received");
            shutdown.cancel();
        }
    }
}

/// Keeps the Windows Ctrl+C behavior and drains later signals during cleanup.
#[cfg(not(unix))]
#[expect(
    clippy::disallowed_methods,
    reason = "shutdown_signal is the one helper that listens for Ctrl+C on Windows"
)]
pub(super) async fn shutdown_signal(shutdown: CancellationToken) {
    let mut waiting = true;
    loop {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(?err, "failed to listen for ctrl_c");
            if waiting {
                shutdown.cancel();
            }
            return;
        }
        if waiting {
            waiting = false;
            tracing::info!("shutdown signal received");
            shutdown.cancel();
        }
    }
}
