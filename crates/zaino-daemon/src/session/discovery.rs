//! A Harness can discover tools before ACP session/new or session/load returns.
//! These registrations grant discovery only. Tool calls require a live Session.

use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq as _;
use tokio::sync::Notify;

struct Entry {
    auth: String,
    orchestration: bool,
    ready: Arc<Notify>,
}

type Entries = Arc<Mutex<Vec<Entry>>>;

#[derive(Clone, Default)]
pub(crate) struct Registry(Entries);

pub(crate) struct Lookup {
    pub(crate) orchestration: bool,
    pub(crate) ready: Arc<Notify>,
}

// Owns a registry reference so a resumed Session can await discovery in a task.
pub(super) struct Registration {
    registry: Registry,
    orchestration: bool,
    ready: Arc<Notify>,
}

impl Registry {
    pub(super) fn register(&self, auth: Option<&str>, orchestration: bool) -> Option<Registration> {
        let auth = auth?;
        let ready = Arc::new(Notify::new());
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Entry {
                auth: auth.to_owned(),
                orchestration,
                ready: ready.clone(),
            });
        Some(Registration {
            registry: self.clone(),
            orchestration,
            ready,
        })
    }

    pub(crate) fn lookup(&self, auth: &str) -> Option<Lookup> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|entry| bool::from(entry.auth.as_bytes().ct_eq(auth.as_bytes())))
            .map(|entry| Lookup {
                orchestration: entry.orchestration,
                ready: entry.ready.clone(),
            })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|entry| !Arc::ptr_eq(&entry.ready, &self.ready));
    }
}

pub(super) async fn missing(registration: Option<&Registration>) -> bool {
    let Some(registration) = registration else {
        return false;
    };
    if !registration.orchestration {
        return false;
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        registration.ready.notified(),
    )
    .await
    .is_err()
}

#[tokio::test]
async fn discovery_is_scoped_to_one_launch() -> anyhow::Result<()> {
    use anyhow::Context as _;
    let registry = Registry::default();
    let launch = registry.register(Some("first"), true);
    let other = registry.register(Some("second"), false);
    assert!(registry.lookup("unknown").is_none());
    let first = registry.lookup("first").context("pending launch")?;
    assert!(first.orchestration);
    first.ready.notify_one();
    assert!(!missing(launch.as_ref()).await);
    let second = registry.lookup("second").context("display-only launch")?;
    assert!(!second.orchestration);
    assert!(!missing(other.as_ref()).await);
    drop(launch);
    assert!(registry.lookup("first").is_none());
    assert!(registry.lookup("second").is_some());
    drop(other);
    assert!(registry.lookup("second").is_none());
    Ok(())
}
