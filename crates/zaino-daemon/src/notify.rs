//! Notifications to all Clients. Each one is serialized once, not once per Client.

use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use tokio::sync::{broadcast, watch};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use zaino_protocol::{JsonRpcNotification, NOTIFY_LISTS_CHANGED, NOTIFY_SESSION_EVENT};

/// A fast Harness must not push a Client out of the channel between two reads.
const CAPACITY: usize = 4096;

#[derive(Clone)]
pub(crate) struct Notifier {
    channel: broadcast::Sender<Outgoing>,
    clients: watch::Sender<usize>,
}

impl Default for Notifier {
    fn default() -> Self {
        Self {
            channel: broadcast::channel(CAPACITY).0,
            clients: watch::Sender::new(0),
        }
    }
}

/// Counts one connected Client until it is dropped.
pub(crate) struct ConnectedClient(watch::Sender<usize>);

impl Drop for ConnectedClient {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

impl Notifier {
    pub(crate) fn send(
        &self,
        notification: JsonRpcNotification,
    ) -> Result<usize, broadcast::error::SendError<Outgoing>> {
        self.channel.send(Outgoing::new(notification))
    }

    /// Tells the Clients to read the Workspace and Session lists again.
    pub(crate) fn lists_changed(&self) {
        drop(self.channel.send(Outgoing::lists_changed()));
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Outgoing> {
        self.channel.subscribe()
    }

    pub(crate) fn connected_client(&self) -> ConnectedClient {
        self.clients.send_modify(|count| *count += 1);
        ConnectedClient(self.clients.clone())
    }

    /// The number of connected Clients.
    pub(crate) fn clients(&self) -> watch::Receiver<usize> {
        self.clients.subscribe()
    }
}

/// One notification, shared by all connections.
#[derive(Clone, Debug)]
pub(crate) struct Outgoing(Arc<Frames>);

#[derive(Debug)]
pub(crate) struct Frames {
    notification: JsonRpcNotification,
    current: OnceLock<Option<Utf8Bytes>>,
    /// For a Client without Session Progress.
    legacy: OnceLock<Option<Utf8Bytes>>,
}

impl Deref for Outgoing {
    type Target = JsonRpcNotification;

    fn deref(&self) -> &Self::Target {
        &self.0.notification
    }
}

impl Outgoing {
    fn new(notification: JsonRpcNotification) -> Self {
        Self(Arc::new(Frames {
            notification,
            current: OnceLock::new(),
            legacy: OnceLock::new(),
        }))
    }

    /// Also for one connection that missed notifications.
    pub(crate) fn lists_changed() -> Self {
        Self::new(JsonRpcNotification::new(
            NOTIFY_LISTS_CHANGED,
            serde_json::json!({}),
        ))
    }

    /// The wire text. `adapt` changes the event of a Session for an older Client.
    pub(crate) fn frame(&self, adapt: Option<fn(&mut serde_json::Value)>) -> Option<Utf8Bytes> {
        let encode = |notification: &JsonRpcNotification| {
            serde_json::to_string(notification)
                .ok()
                .map(Utf8Bytes::from)
        };
        match adapt {
            Some(adapt) if self.method == NOTIFY_SESSION_EVENT => self.0.legacy.get_or_init(|| {
                let mut notification = self.0.notification.clone();
                if let Some(event) = notification.params.as_mut() {
                    adapt(event);
                }
                encode(&notification)
            }),
            _ => self.0.current.get_or_init(|| encode(&self.0.notification)),
        }
        .clone()
    }
}
