//! Daemon connection and offline/Retry state machine (`DESIGN.md` §10.5, §15.4).

use std::time::Duration;

use zaino_protocol::{DaemonCapabilities, InitializeResult};

use crate::daemon_client::DaemonNotification;
use crate::model::workspaces::DaemonId;

/// A Session on a non-selected Daemon that waits for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WaitingSession {
    pub(crate) daemon: DaemonId,
    pub(crate) session_id: String,
    pub(crate) waiting_since_ms: u64,
}

/// Summary of waiting Sessions across the Daemons other than the selected one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OtherDaemonWaiting {
    pub(crate) count: usize,
    pub(crate) oldest: Option<WaitingSession>,
}

impl OtherDaemonWaiting {
    pub(crate) fn from_sessions(sessions: impl IntoIterator<Item = WaitingSession>) -> Self {
        let mut sessions: Vec<_> = sessions.into_iter().collect();
        let count = sessions.len();
        sessions.sort_by(|left, right| {
            left.waiting_since_ms
                .cmp(&right.waiting_since_ms)
                .then_with(|| left.daemon.0.cmp(&right.daemon.0))
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        Self {
            count,
            oldest: sessions.into_iter().next(),
        }
    }
}

/// First delay before an automatic reconnect attempt after a dropped connection.
pub const INITIAL_RECONNECT_DELAY: Duration = Duration::from_secs(1);
/// Longest delay between two automatic reconnect attempts.
pub const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(30);

/// Capped exponential backoff for automatic Daemon reconnect attempts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectBackoff {
    next: Duration,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            next: INITIAL_RECONNECT_DELAY,
        }
    }
}

impl ReconnectBackoff {
    /// Returns the delay for the next attempt and advances the backoff.
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = self
            .next
            .checked_mul(2)
            .map_or(MAX_RECONNECT_DELAY, |next| next.min(MAX_RECONNECT_DELAY));
        delay
    }

    /// Returns the delay the next call to [`Self::next_delay`] will return.
    pub const fn delay(&self) -> Duration {
        self.next
    }

    /// Restores the initial delay after a successful connection.
    pub fn reset(&mut self) {
        self.next = INITIAL_RECONNECT_DELAY;
    }
}

/// Lifecycle state of the Client's connection to the local `zaino-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionState {
    /// Initial auto-start / WebSocket handshake in progress.
    #[default]
    Connecting,
    /// Authenticated and initialized with `zaino-daemon`.
    Connected {
        /// Daemon semantic version reported by `initialize`.
        daemon_version: String,
        /// Configured Machine identity on the Daemon, if any.
        machine: Option<String>,
        /// Daemon capability flags negotiated during `initialize`.
        capabilities: DaemonCapabilities,
    },
    /// Daemon is unavailable; Client renders the centered offline state with Retry.
    Offline {
        /// Human-readable failure reason (never contains auth tokens).
        reason: String,
        /// Whether the automatic reconnect loop has a retry scheduled.
        retry_pending: bool,
    },
    /// User triggered Retry from the offline state.
    Retrying,
}

impl ConnectionState {
    /// Transitions into [`Self::Connected`] from a successful `initialize` response.
    pub fn mark_connected(&mut self, init: InitializeResult) {
        *self = Self::Connected {
            daemon_version: init.daemon_version,
            machine: init.machine,
            capabilities: init.capabilities,
        };
    }

    /// Transitions into [`Self::Offline`] with a user-facing reason.
    pub fn mark_offline(&mut self, reason: impl Into<String>) {
        *self = Self::Offline {
            reason: reason.into(),
            retry_pending: false,
        };
    }

    /// Marks whether an automatic reconnect attempt is scheduled.
    ///
    /// Returns `true` when the stored value changed.
    pub fn set_retry_pending(&mut self, pending: bool) -> bool {
        match self {
            Self::Offline { retry_pending, .. } => {
                let changed = *retry_pending != pending;
                *retry_pending = pending;
                changed
            }
            Self::Connecting | Self::Connected { .. } | Self::Retrying => false,
        }
    }

    /// Returns `true` when an automatic reconnect attempt is scheduled.
    pub const fn retry_pending(&self) -> bool {
        matches!(
            self,
            Self::Offline {
                retry_pending: true,
                ..
            }
        )
    }

    /// Transitions from [`Self::Offline`] to [`Self::Retrying`] when the user clicks Retry.
    ///
    /// Returns `true` if a retry attempt should be started.
    pub fn begin_retry(&mut self) -> bool {
        match self {
            Self::Offline { .. } => {
                *self = Self::Retrying;
                true
            }
            Self::Connecting | Self::Connected { .. } | Self::Retrying => false,
        }
    }

    /// Applies a transport notification, moving a live connection to [`Self::Offline`] when
    /// the WebSocket closes.
    pub fn apply_notification(&mut self, notification: &DaemonNotification) {
        if let DaemonNotification::ConnectionClosed { reason } = notification {
            self.mark_offline(reason.clone());
        }
    }

    /// Returns `true` when the Client has an active initialized Daemon connection.
    pub const fn is_connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    /// Returns `true` when the Client is in the offline state.
    pub const fn is_offline(&self) -> bool {
        matches!(self, Self::Offline { .. })
    }
}

#[cfg(test)]
mod tests {
    use zaino_protocol::{DaemonCapabilities, InitializeResult, ProtocolVersion};

    use super::ConnectionState;
    use crate::daemon_client::DaemonNotification;

    #[test]
    fn connection_state_transitions_between_connecting_connected_offline_and_retrying() {
        let mut state = ConnectionState::default();
        assert_eq!(state, ConnectionState::Connecting);
        assert!(!state.begin_retry());

        state.mark_offline("connection refused");
        assert!(state.is_offline());
        assert!(!state.is_connected());

        assert!(state.begin_retry());
        assert_eq!(state, ConnectionState::Retrying);
        assert!(!state.begin_retry());

        state.mark_connected(InitializeResult {
            container: false,
            host_paths: std::collections::BTreeMap::new(),
            daemon_proof: None,
            protocol_version: ProtocolVersion::CURRENT,
            daemon_version: "0.1.0".to_owned(),
            machine: Some("workstation".to_owned()),
            capabilities: DaemonCapabilities {
                live_notifications: true,
                agent_config: true,
                skill_packages: true,
                store_sync: true,
                sessions: false,
                lineups: false,
                usage: false,
                list_notifications: false,
                agent_images: false,
                rich_views: false,
                supported_harnesses: Vec::new(),
            },
        });
        assert!(state.is_connected());
        assert!(!state.is_offline());

        state.apply_notification(&DaemonNotification::ConnectionClosed {
            reason: "Daemon closed the WebSocket".to_owned(),
        });
        assert!(state.is_offline());
    }
}
