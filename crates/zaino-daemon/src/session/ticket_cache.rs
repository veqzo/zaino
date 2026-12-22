//! One worker owns all GitHub resources, including Specs shared by several Tickets.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    ParentSpec, SessionDto, SessionEventKind, SessionProgress, TicketError, TicketSnapshot,
};

use super::github::{Conditional, Key, Limits, Reader, ReaderConfig, Resource};
use super::{SessionEntry, SessionError, SessionManager, now_epoch_ms, record_and_emit};

const MERGE_MS: u64 = 5000;
const TIMER_MS: u64 = 60_000;

#[derive(Default)]
pub(crate) struct Shown {
    pub(crate) subscribed: HashSet<String>,
    pub(crate) sidebar: HashSet<String>,
}

pub(crate) type Visibility = watch::Sender<Shown>;

#[derive(Default)]
pub(super) struct Requests {
    clients: Vec<watch::Receiver<Shown>>,
    writes: HashSet<Key>,
    manual: Vec<(Key, oneshot::Sender<()>)>,
}

#[derive(Default)]
struct Entry {
    bound: HashSet<String>,
    resource: Option<Resource>,
    published: TicketSnapshot,
    error: Option<TicketError>,
    success_ms: Option<u64>,
    last_ms: u64,
    allowed_ms: u64,
    failures: u32,
    pending: Option<Trigger>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Trigger {
    Write,
    // Binding changes and manual refreshes bypass only the budget floor.
    BindingOrManual,
}

impl Entry {
    fn schedule(&mut self, trigger: Trigger) {
        self.pending = self.pending.max(Some(trigger));
    }

    fn parent(&self) -> Option<&Key> {
        self.resource.as_ref()?.parent.as_ref()
    }

    fn due(&self, visible: bool, limits: Option<&Limits>) -> Option<u64> {
        let mut due = match self.pending {
            Some(_) => self.allowed_ms,
            None if visible => self.allowed_ms.max(self.last_ms + TIMER_MS),
            None => return None,
        };
        if let Some(limits) = limits {
            due = due.max(limits.retry_ms);
            if self.pending != Some(Trigger::BindingOrManual) {
                due = due.max(limits.budget_ms);
            }
        }
        Some(due)
    }

    async fn refresh(&mut self, reader: Option<&mut Reader>, key: &Key) {
        let mut conditional = Conditional {
            tag: self.resource.as_ref().and_then(|r| r.etag.clone()),
            poll_ms: 0,
        };
        self.pending = None;
        let result = if let Some(reader) = reader {
            reader.refresh(key, &mut conditional).await
        } else {
            Err(TicketError::Network)
        };
        self.last_ms = now_epoch_ms();
        self.allowed_ms = conditional.poll_ms.max(self.last_ms + MERGE_MS);
        match result {
            Ok(data) => {
                if let Some(data) = data {
                    self.resource = Some(data);
                }
                self.success_ms = Some(now_epoch_ms());
                self.error = None;
                self.failures = 0;
            }
            Err(error) => {
                self.error = Some(error);
                if error == TicketError::NotFound {
                    self.resource = None;
                }
                self.allowed_ms = self
                    .allowed_ms
                    .max(now_epoch_ms() + (MERGE_MS << self.failures.min(6)));
                self.failures = self.failures.saturating_add(1);
            }
        }
    }

    fn snapshot(&self, cache: &HashMap<Key, Entry>) -> Option<TicketSnapshot> {
        if self.last_ms == 0 {
            return None;
        }
        let parent = self.parent().and_then(|p| cache.get(p));
        if let Some(error) = self.error.or_else(|| parent.and_then(|p| p.error)) {
            let mut s = if error == TicketError::NotFound {
                TicketSnapshot::default()
            } else {
                self.published.clone()
            };
            s.stale = s.ticket.is_some();
            s.error_reason = Some(error);
            return Some(s);
        }
        let r = self.resource.as_ref()?;
        let mut data = r.data.clone();
        if let Some(key) = &r.parent {
            let p = &parent?.resource.as_ref()?.data;
            data.spec = Some(ParentSpec {
                number: key.number,
                title: p.title.clone(),
                counts: p.counts.clone().unwrap_or_default(),
            });
        }
        Some(TicketSnapshot {
            ticket: Some(data),
            last_updated_ms: self.success_ms.max(parent.and_then(|p| p.success_ms)),
            ..Default::default()
        })
    }
}

impl SessionManager {
    fn ticket_key(&self, dto: &SessionDto) -> Option<Key> {
        if dto.archived {
            return None;
        }
        let binding = dto.progress.as_ref()?.binding.as_ref()?;
        let remote = self.workspaces.github_remote(&dto.workspace_id).ok()??;
        Some(Key {
            host: remote.host,
            repo: binding.repo.to_ascii_lowercase(),
            number: binding.number,
        })
    }

    pub(crate) async fn client_visibility(&self) -> Visibility {
        let (tx, rx) = watch::channel(Shown::default());
        let mut requests = self.ticket_requests.lock().await;
        requests.clients.retain(|c| c.has_changed().is_ok());
        requests.clients.push(rx);
        tx
    }

    pub(crate) fn visibility_changed(&self) {
        self.ticket_bindings_changed.notify_one();
    }

    pub(super) async fn ticket_writes(&self, host: &str, writes: &[super::gh_write::GhWrite]) {
        {
            let mut requests = self.ticket_requests.lock().await;
            if !*self.github_enabled.borrow() {
                return;
            }
            for write in writes {
                if let Some(repo) = &write.repo {
                    requests.writes.insert(Key {
                        host: host.to_owned(),
                        repo: repo.to_ascii_lowercase(),
                        number: write.number,
                    });
                }
            }
        }
        self.visibility_changed();
    }

    pub(crate) async fn manual_refresh(
        &self,
        id: &str,
        stop: CancellationToken,
    ) -> Result<Option<SessionProgress>, SessionError> {
        let dto = self.get(id).await?;
        if let Some(key) = self.ticket_key(&dto) {
            let (tx, rx) = oneshot::channel();
            {
                let mut requests = self.ticket_requests.lock().await;
                if !*self.github_enabled.borrow() {
                    return Ok(dto.progress);
                }
                requests.manual.push((key, tx));
            }
            self.visibility_changed();
            tokio::select! { _ = rx => {}, () = stop.cancelled() => {} }
            return Ok(self.get(id).await?.progress);
        }
        Ok(dto.progress)
    }

    pub(crate) async fn read_tickets(&self, config: ReaderConfig, shutdown: CancellationToken) {
        let mut enabled = self.github_enabled.subscribe();
        loop {
            let active = *enabled.borrow_and_update();
            if !active {
                let mut requests = self.ticket_requests.lock().await;
                requests.manual.clear();
                requests.writes.clear();
            }
            // Dropping the reader cancels in-flight work and discards scheduled polls.
            tokio::select! {
                biased;
                () = shutdown.cancelled(), if !active => return,
                _ = enabled.changed() => {},
                () = self.read_enabled_tickets(config.clone(), shutdown.clone()), if active => return,
            }
        }
    }

    pub(crate) fn set_github_tickets(&self, show: bool) {
        self.github_enabled.send_if_modified(|enabled| {
            let changed = *enabled != show;
            *enabled = show;
            changed
        });
    }

    async fn read_enabled_tickets(&self, config: ReaderConfig, shutdown: CancellationToken) {
        let mut reader = Reader::new(config, shutdown.clone()).ok();
        let mut cache: HashMap<Key, Entry> = HashMap::new();
        let mut waiters = Vec::new();
        loop {
            let (shown, writes, manual) = {
                let mut requests = self.ticket_requests.lock().await;
                requests.clients.retain(|c| c.has_changed().is_ok());
                let mut shown = HashSet::new();
                for client in &requests.clients {
                    let v = client.borrow();
                    shown.extend(v.subscribed.union(&v.sidebar).cloned());
                }
                (
                    shown,
                    std::mem::take(&mut requests.writes),
                    std::mem::take(&mut requests.manual),
                )
            };
            let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
            let mut bindings: HashMap<Key, Vec<(String, Arc<SessionEntry>)>> = HashMap::new();
            for entry in entries {
                let record = entry.record.lock().await;
                if let Some(key) = self.ticket_key(&record.dto) {
                    bindings
                        .entry(key)
                        .or_default()
                        .push((record.dto.id.clone(), entry.clone()));
                }
            }
            let mut live = HashSet::new();
            let mut visible = HashSet::new();
            let mut forced = HashSet::new();
            for (key, sessions) in &bindings {
                let entry = cache.entry(key.clone()).or_default();
                let bound = sessions
                    .iter()
                    .map(|(id, _)| id.clone())
                    .collect::<HashSet<_>>();
                let resources = std::iter::once(key).chain(entry.parent()).cloned();
                if !bound.is_subset(&entry.bound) {
                    forced.extend(resources.clone());
                }
                if !bound.is_disjoint(&shown) {
                    visible.extend(resources.clone());
                }
                live.extend(resources);
                entry.bound = bound;
            }
            cache.retain(|key, e| {
                if !bindings.contains_key(key) {
                    e.bound.clear();
                }
                live.contains(key)
            });
            for (key, done) in manual {
                if bindings.contains_key(&key) && !done.is_closed() {
                    forced.insert(key.clone());
                    forced.extend(cache.get(&key).and_then(Entry::parent).cloned());
                    waiters.push((key, done));
                }
            }
            for key in writes.intersection(&live) {
                cache
                    .entry(key.clone())
                    .or_default()
                    .schedule(Trigger::Write);
            }
            for key in forced {
                cache
                    .entry(key)
                    .or_default()
                    .schedule(Trigger::BindingOrManual);
            }
            let mut next = u64::MAX;
            let mut discover = Vec::new();
            for (key, entry) in &mut cache {
                let limits = reader.as_ref().and_then(|r| r.limits.get(&key.host));
                let Some(due) = entry.due(visible.contains(key), limits) else {
                    continue;
                };
                if due > now_epoch_ms() {
                    next = next.min(due);
                    continue;
                }
                if shutdown.is_cancelled() {
                    return;
                }
                let old_parent = entry.parent().cloned();
                let trigger = entry.pending.unwrap_or(Trigger::Write);
                entry.refresh(reader.as_mut(), key).await;
                if shutdown.is_cancelled() {
                    return;
                }
                if bindings.contains_key(key)
                    && let Some(parent) = entry.parent()
                    && Some(parent) != old_parent.as_ref()
                {
                    discover.push((parent.clone(), trigger));
                }
                // Recompute deadlines after response headers or a changed parent.
                next = 0;
            }
            for (parent, trigger) in discover {
                if let std::collections::hash_map::Entry::Vacant(slot) = cache.entry(parent) {
                    slot.insert(Entry::default()).schedule(trigger);
                }
                next = 0;
            }
            for (key, sessions) in &bindings {
                let Some(entry) = cache.get(key) else {
                    continue;
                };
                if entry.pending == Some(Trigger::BindingOrManual) {
                    continue;
                }
                let Some(snapshot) = entry.snapshot(&cache) else {
                    continue;
                };
                if let Some(entry) = cache.get_mut(key) {
                    entry.published.clone_from(&snapshot);
                }
                for (_, session) in sessions {
                    let mut record = session.record.lock().await;
                    if self.ticket_key(&record.dto).as_ref() != Some(key) {
                        continue;
                    }
                    if let Some(progress) = &mut record.dto.progress
                        && progress.github != snapshot
                    {
                        progress.github.clone_from(&snapshot);
                        let progress = progress.clone();
                        record_and_emit(
                            &mut record,
                            &self.notifications,
                            SessionEventKind::ProgressChanged { progress },
                        );
                    }
                }
            }
            for (_, done) in waiters.extract_if(.., |(key, done)| {
                done.is_closed()
                    || !bindings.contains_key(key)
                    || !cache.get(key).is_some_and(|entry| {
                        entry.pending.is_some()
                            || entry
                                .parent()
                                .and_then(|p| cache.get(p))
                                .is_some_and(|parent| parent.pending.is_some())
                    })
            }) {
                let _delivery = done.send(());
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.ticket_bindings_changed.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(next.saturating_sub(now_epoch_ms()))), if next != u64::MAX => {}
            }
        }
    }
}
