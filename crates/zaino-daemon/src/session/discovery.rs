//! A Harness can discover tools before ACP session/new or session/load returns.
//! These registrations grant discovery only. Tool calls require a live Session.

use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq as _;
use tokio::sync::Notify;

type Entries = Arc<Mutex<Vec<(String, Arc<Notify>)>>>;

#[derive(Clone, Default)]
pub(crate) struct Registry(Entries);

// Owns a registry reference so a resumed Session can await discovery in a task.
pub(super) struct Registration {
    registry: Registry,
    ready: Arc<Notify>,
}

impl Registry {
    pub(super) fn register(&self, auth: Option<&str>) -> Option<Registration> {
        let auth = auth?;
        let ready = Arc::new(Notify::new());
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((auth.to_owned(), ready.clone()));
        Some(Registration {
            registry: self.clone(),
            ready,
        })
    }

    pub(crate) fn lookup(&self, auth: &str) -> Option<Arc<Notify>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(expected, _)| bool::from(expected.as_bytes().ct_eq(auth.as_bytes())))
            .map(|(_, ready)| ready.clone())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(_, ready)| !Arc::ptr_eq(ready, &self.ready));
    }
}

pub(super) async fn missing(registration: Option<&Registration>) -> bool {
    let Some(registration) = registration else {
        return false;
    };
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
    let launch = registry.register(Some("first"));
    let other = registry.register(Some("second"));
    assert!(registry.lookup("unknown").is_none());
    registry
        .lookup("first")
        .context("pending launch")?
        .notify_one();
    assert!(!missing(launch.as_ref()).await);
    drop(launch);
    assert!(registry.lookup("first").is_none());
    assert!(registry.lookup("second").is_some());
    drop(other);
    assert!(registry.lookup("second").is_none());
    Ok(())
}
