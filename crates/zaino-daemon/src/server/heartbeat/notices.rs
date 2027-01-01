use super::{Engine, Entry, Registry, UsageEvent};
use std::collections::{HashMap, HashSet};
use zaino_protocol::{
    JsonRpcNotification, NOTIFY_TRIGGER_CREATED, NOTIFY_TRIGGER_DELETED, NOTIFY_TRIGGER_PAUSED,
    NOTIFY_TRIGGER_RESUMED, NOTIFY_TRIGGER_RUN_ENDED, NOTIFY_TRIGGER_UPDATED,
};

impl Entry {
    pub(super) fn notice(&self, method: &str) -> JsonRpcNotification {
        let mut params = serde_json::json!({"id":self.item.id,"kind":self.item.config.kind_name()});
        if let Some(name) = &self.item.created_by {
            params["created_by"] = name.clone().into();
        }
        JsonRpcNotification::new(method, params)
    }
    fn pause_change(&self, previous: Option<&str>) -> Option<JsonRpcNotification> {
        let reason = self.item.pause_reason.as_deref();
        (previous != reason).then(|| {
            self.notice(if reason.is_some() {
                NOTIFY_TRIGGER_PAUSED
            } else {
                NOTIFY_TRIGGER_RESUMED
            })
        })
    }
}

impl Registry {
    pub(super) fn command_notices(
        &mut self,
        previous: &Self,
        update: Option<&str>,
        running: &HashSet<String>,
    ) {
        let mut old: HashMap<_, _> = previous
            .entries
            .iter()
            .map(|e| (e.item.id.as_str(), e))
            .collect();
        for entry in &self.entries {
            let id = entry.item.id.as_str();
            if let Some(before) = old.remove(id) {
                if update == Some(id) {
                    self.notices.push(entry.notice(NOTIFY_TRIGGER_UPDATED));
                }
                self.notices
                    .extend(entry.pause_change(before.item.pause_reason.as_deref()));
            } else {
                self.notices.push(entry.notice(NOTIFY_TRIGGER_CREATED));
            }
        }
        self.request_notices(previous);
        for entry in old.into_values() {
            if running.contains(&entry.item.id) {
                self.notices.push(entry.notice(NOTIFY_TRIGGER_RUN_ENDED));
            }
            self.notices.push(entry.notice(NOTIFY_TRIGGER_DELETED));
        }
    }

    fn request_notices(&mut self, previous: &Self) {
        let notice = |method, id: &str| {
            JsonRpcNotification::new(
                method,
                serde_json::json!({"id":id,"kind":"schedule_request"}),
            )
        };
        let waiting =
            |registry: &Self, id: &str| registry.schedule_requests.iter().any(|r| r.id == id);
        let created = self
            .schedule_requests
            .iter()
            .filter(|r| !waiting(previous, &r.id))
            .map(|r| notice(NOTIFY_TRIGGER_CREATED, &r.id));
        let removed = previous
            .schedule_requests
            .iter()
            .filter(|r| !waiting(self, &r.id))
            .map(|r| notice(NOTIFY_TRIGGER_DELETED, &r.id));
        let notices: Vec<_> = created.chain(removed).collect();
        self.notices.extend(notices);
    }

    pub(super) fn observe_changes(&mut self, event: UsageEvent, now: i64) -> bool {
        let previous: Vec<_> = self
            .entries
            .iter()
            .map(|e| e.item.pause_reason.clone())
            .collect();
        if !self.observe(event, now) {
            return false;
        }
        for (entry, reason) in self.entries.iter().zip(previous) {
            self.notices.extend(entry.pause_change(reason.as_deref()));
        }
        true
    }
}

impl<C> Engine<C> {
    pub(super) fn publish(&mut self, registry: Registry) {
        self.registry = registry;
        self.flush_notices();
    }

    pub(super) fn flush_notices(&mut self) {
        for notice in self.registry.notices.drain(..) {
            if let Some(notifier) = &self.notifications {
                drop(notifier.send(notice));
            }
        }
    }
}
