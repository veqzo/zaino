//! Shared limits for tests.

use std::time::Duration;

/// Real-time watchdog that ends a hung test.
pub const WATCHDOG: Duration = Duration::from_secs(60);
