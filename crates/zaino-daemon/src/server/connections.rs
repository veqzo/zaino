use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio_util::sync::CancellationToken;

/// Identifies one authenticated Client connection for the life of this process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ConnectionId(u64);

#[derive(Clone, Default)]
pub(super) struct Connections(Arc<Mutex<HashMap<ConnectionId, CancellationToken>>>);

impl Connections {
    fn active(&self) -> MutexGuard<'_, HashMap<ConnectionId, CancellationToken>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn register(&self, stop: &CancellationToken) -> Registration {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = ConnectionId(NEXT.fetch_add(1, Ordering::Relaxed));
        self.active().insert(id, stop.clone());
        Registration {
            id,
            connections: self.clone(),
        }
    }

    pub(super) fn ids(&self) -> Vec<ConnectionId> {
        self.active().keys().copied().collect()
    }

    pub(super) fn close(&self, id: ConnectionId) {
        let stop = self.active().get(&id).cloned();
        if let Some(stop) = stop {
            stop.cancel();
        }
    }
}

pub(super) struct Registration {
    id: ConnectionId,
    connections: Connections,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.connections.active().remove(&self.id);
    }
}
