//! Notifications to connected Clients. Each one is serialized once, not once per Client.

use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use tokio::sync::{broadcast, watch};
use zaino_protocol::{
    Frame, FrameTooLarge, JsonRpcNotification, NOTIFY_LISTS_CHANGED, NOTIFY_SESSION_EVENT,
};

/// A fast Harness must not push a Client out of the channel between two reads.
const CAPACITY: usize = 4096;

#[derive(Clone)]
pub(crate) struct Notifier {
    channel: broadcast::Sender<Outgoing>,
    clients: watch::Sender<usize>,
    attention: watch::Sender<Vec<Recipient>>,
}

impl Default for Notifier {
    fn default() -> Self {
        Self {
            channel: broadcast::channel(CAPACITY).0,
            clients: watch::Sender::new(0),
            attention: watch::Sender::new(Vec::new()),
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

#[derive(Clone)]
struct Recipient {
    id: Arc<()>,
    has_focused: bool,
}

pub(crate) struct AttentionClient {
    id: Arc<()>,
    recipients: watch::Sender<Vec<Recipient>>,
}

impl AttentionClient {
    pub(crate) fn focus(&self) {
        self.recipients.send_modify(|clients| {
            clients.retain(|client| !Arc::ptr_eq(&client.id, &self.id));
            clients.push(Recipient {
                id: self.id.clone(),
                has_focused: true,
            });
        });
    }

    pub(crate) fn accepts(&self, outgoing: &Outgoing) -> bool {
        outgoing.method != zaino_protocol::NOTIFY_SESSION_ATTENTION
            || outgoing
                .0
                .recipient
                .as_ref()
                .is_some_and(|id| Arc::ptr_eq(id, &self.id))
    }
}

impl Drop for AttentionClient {
    fn drop(&mut self) {
        self.recipients
            .send_modify(|clients| clients.retain(|client| !Arc::ptr_eq(&client.id, &self.id)));
    }
}

impl Notifier {
    pub(crate) fn initialized_client(&self) -> AttentionClient {
        let id = Arc::new(());
        self.attention.send_modify(|clients| {
            let index = clients.partition_point(|client| !client.has_focused);
            clients.insert(
                index,
                Recipient {
                    id: id.clone(),
                    has_focused: false,
                },
            );
        });
        AttentionClient {
            id,
            recipients: self.attention.clone(),
        }
    }

    pub(crate) fn send(
        &self,
        notification: JsonRpcNotification,
    ) -> Result<usize, broadcast::error::SendError<Outgoing>> {
        let recipient = if notification.method == zaino_protocol::NOTIFY_SESSION_ATTENTION {
            self.attention
                .borrow()
                .last()
                .map(|client| client.id.clone())
        } else {
            None
        };
        self.channel
            .send(Outgoing::targeted(notification, recipient))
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
    recipient: Option<Arc<()>>,
    notification: JsonRpcNotification,
    current: OnceLock<Result<Frame, FrameTooLarge>>,
}

impl Deref for Outgoing {
    type Target = JsonRpcNotification;

    fn deref(&self) -> &Self::Target {
        &self.0.notification
    }
}

impl Outgoing {
    fn new(notification: JsonRpcNotification) -> Self {
        Self::targeted(notification, None)
    }
    fn targeted(notification: JsonRpcNotification, recipient: Option<Arc<()>>) -> Self {
        Self(Arc::new(Frames {
            recipient,
            notification,
            current: OnceLock::new(),
        }))
    }

    /// Also for one connection that missed notifications.
    pub(crate) fn lists_changed() -> Self {
        Self::new(JsonRpcNotification::new(
            NOTIFY_LISTS_CHANGED,
            serde_json::json!({}),
        ))
    }

    /// The checked wire frame. `adapt` changes the event of a Session for an older Client.
    pub(crate) fn frame(
        &self,
        adapt: Option<impl Fn(&mut serde_json::Value)>,
    ) -> Result<Frame, FrameTooLarge> {
        let encode =
            |notification: &JsonRpcNotification| Frame::encode(notification, &notification.method);
        match adapt {
            Some(adapt) if self.method == NOTIFY_SESSION_EVENT => {
                let mut notification = self.0.notification.clone();
                if let Some(event) = notification.params.as_mut() {
                    adapt(event);
                }
                encode(&notification)
            }
            _ => self
                .0
                .current
                .get_or_init(|| encode(&self.0.notification))
                .clone(),
        }
    }
}
