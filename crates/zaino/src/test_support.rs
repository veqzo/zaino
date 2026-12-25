//! Shared limits for Client tests.

use std::time::{Duration, Instant};

/// Real-time watchdog that ends a hung Client test.
pub(crate) const WATCHDOG: Duration = Duration::from_secs(60);

/// Returns the common watchdog deadline for a test wait.
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
pub(crate) fn deadline() -> Instant {
    Instant::now() + WATCHDOG
}
