//! Lets blocking waits sleep until something happens, so they need no short poll.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

/// Keeps a cancel notification registered until it is dropped.
pub(crate) struct CancelWake {
    _registration: Pin<Box<WaitForCancellationFutureOwned>>,
}

struct Notify<F>(F);

impl<F: Fn() + Send + Sync + 'static> Wake for Notify<F> {
    fn wake(self: Arc<Self>) {
        (self.0)();
    }
}

/// Calls `notify` when `token` is cancelled, also from a thread without a runtime.
/// `notify` must not block: it runs on the cancelling thread.
pub(crate) fn on_cancel(
    token: &CancellationToken,
    notify: impl Fn() + Send + Sync + 'static,
) -> CancelWake {
    let notify = Arc::new(Notify(notify));
    let waker = Waker::from(Arc::clone(&notify));
    let mut registration = Box::pin(token.clone().cancelled_owned());
    if registration
        .as_mut()
        .poll(&mut Context::from_waker(&waker))
        .is_ready()
    {
        (notify.0)();
    }
    CancelWake {
        _registration: registration,
    }
}

/// Delays between exit checks of a child whose output pipes are already closed.
///
/// This poll stays: `std` has no wait with a time limit, and reaping on another
/// thread would let a later kill reach a reused PID. A process normally closes its
/// pipes while it exits, so the first delay is enough. The delay grows for a child
/// that closed its output and keeps running.
pub(crate) struct ExitBackoff(Duration);

impl Default for ExitBackoff {
    fn default() -> Self {
        Self(Duration::from_millis(1))
    }
}

impl ExitBackoff {
    pub(crate) fn next_delay(&mut self) -> Duration {
        let delay = self.0;
        self.0 = (delay * 2).min(Duration::from_millis(100));
        delay
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn wakes_for_a_later_and_an_earlier_cancel() {
        let token = CancellationToken::new();
        let (sender, woken) = mpsc::channel();
        let later = sender.clone();
        let _later = on_cancel(&token, move || {
            later.send("later").ok();
        });
        assert!(woken.try_recv().is_err());
        token.cancel();
        assert_eq!(woken.recv_timeout(Duration::from_secs(5)), Ok("later"));
        let _earlier = on_cancel(&token, move || {
            sender.send("earlier").ok();
        });
        assert_eq!(woken.try_recv(), Ok("earlier"));
    }
}
