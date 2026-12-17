//! Optional RTK integration on the connected Machine.
use serde::{Deserialize, Serialize};
/// Probe RTK on the Daemon.
pub const METHOD_RTK_STATUS: &str = "rtk.status";
/// Run the Machine's installer after confirmation.
pub const METHOD_RTK_INSTALL: &str = "rtk.install";
/// Add the Store hooks without approving native commands.
pub const METHOD_RTK_WIRE: &str = "rtk.wire";
/// Explicit consent for one installation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RtkInstallParams {
    /// True only after the user accepts the install prompt.
    pub confirmed: bool,
}
/// Result of each RTK operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtkStatus {
    /// Version line, absent when the executable is missing.
    pub version: Option<String>,
    /// Both Store definitions match. Native approval is separate.
    pub wired: bool,
}
