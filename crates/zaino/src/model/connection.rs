//! Daemon connection and offline/Retry state machine (`DESIGN.md` §10.5, §15.4).

use zaino_protocol::{DaemonCapabilities, InitializeResult};

use crate::daemon_client::DaemonNotification;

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
        };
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
