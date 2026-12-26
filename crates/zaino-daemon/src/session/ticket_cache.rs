//! One worker owns all GitHub resources, including Specs shared by several Tickets.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    BindingSource, JsonRpcError, ParentSpec, SessionDto, SessionEventKind, SessionProgress,
    TicketBinding, TicketError, TicketSnapshot,
};

use super::github::{Conditional, Key, Limits, Reader, ReaderConfig, Resource};
use super::{SessionEntry, SessionError, SessionManager, now_epoch_ms, record_and_emit};

type PinResult = Result<Option<SessionProgress>, JsonRpcError>;
struct PinRequest {
    id: String,
    key: Key,
    binding: TicketBinding,
    reply: oneshot::Sender<PinResult>,
}

const MERGE_MS: u64 = 5000;
const TIMER_MS: u64 = 60_000;

#[derive(Clone, Copy)]
struct Timers {
    merge_ms: u64,
    timer_ms: u64,
}

impl Timers {
    fn from_config(config: &ReaderConfig) -> Self {
        #[cfg(feature = "test-support")]
        {
            Self {
                merge_ms: config.merge_ms.unwrap_or(MERGE_MS),
                timer_ms: config.timer_ms.unwrap_or(TIMER_MS),
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = config;
            Self {
                merge_ms: MERGE_MS,
                timer_ms: TIMER_MS,
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Shown {
    pub(crate) subscribed: HashSet<String>,
    pub(crate) sidebar: HashSet<String>,
}

type Bindings = HashMap<Key, Vec<(String, Arc<SessionEntry>)>>;
pub(crate) type Visibility = watch::Sender<Shown>;

#[derive(Default)]
pub(super) struct Requests {
    clients: Vec<watch::Receiver<Shown>>,
    writes: HashSet<Key>,
    pins: Vec<PinRequest>,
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

    fn due(&self, visible: bool, limits: Option<&Limits>, timers: Timers) -> Option<u64> {
        let mut due = match self.pending {
            Some(_) => self.allowed_ms,
            None if visible => self.allowed_ms.max(self.last_ms + timers.timer_ms),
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

    async fn refresh(&mut self, reader: Option<&mut Reader>, key: &Key, timers: Timers) {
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
        self.allowed_ms = conditional.poll_ms.max(self.last_ms + timers.merge_ms);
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
                    .max(now_epoch_ms() + (timers.merge_ms << self.failures.min(6)));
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
        // Reads that waited for a Client can run now.
        self.visibility_changed();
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

    pub(crate) async fn pin(
        &self,
        params: zaino_protocol::PinProgressParams,
        stop: CancellationToken,
    ) -> PinResult {
        let id = params.session_id;
        let Some(input) = params.ticket else {
            return self
                .set_pin(&id, true, None, TicketSnapshot::default())
                .await;
        };
        let invalid = || JsonRpcError::invalid_params("Invalid Ticket reference");
        let (repo, number) = zaino_protocol::parse_ticket_reference(&input).ok_or_else(invalid)?;
        let dto = self
            .get(&id)
            .await
            .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
        let remote = self
            .workspaces
            .github_remote(&dto.workspace_id)
            .map_err(|e| JsonRpcError::domain_error(e.to_string()))?
            .ok_or_else(invalid)?;
        let repo = repo.unwrap_or(&remote.repository);
        zaino_protocol::parse_ticket_reference(&format!("{repo}#{number}")).ok_or_else(invalid)?;
        let key = Key {
            host: remote.host,
            repo: repo.to_ascii_lowercase(),
            number,
        };
        let binding = TicketBinding {
            repo: repo.to_owned(),
            number,
            source: BindingSource::Pin,
        };
        let (reply, rx) = oneshot::channel();
        let unavailable = || JsonRpcError::domain_error("Ticket validation unavailable");
        {
            let mut requests = self.ticket_requests.lock().await;
            if !*self.github_enabled.borrow() {
                return Err(unavailable());
            }
            requests.pins.push(PinRequest {
                id,
                key,
                binding,
                reply,
            });
        }
        self.visibility_changed();
        tokio::select! {
        result=rx=>result.map_err(|_|unavailable())?,
        ()=stop.cancelled()=>Err(unavailable())
        }
    }

    pub(crate) async fn set_pin(
        &self,
        id: &str,
        pinned: bool,
        binding: Option<TicketBinding>,
        github: TicketSnapshot,
    ) -> PinResult {
        let entry = self
            .lookup(id)
            .await
            .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
        let mut record = self
            .loaded(&entry)
            .await
            .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
        if record.dto.archived || record.archiving {
            return Err(JsonRpcError::domain_error("Session is archived"));
        }
        let mut progress = record.dto.progress.clone().unwrap_or_default();
        if !pinned && !progress.pinned {
            return Ok(record.dto.progress.clone());
        }
        let mut meta = record.metadata();
        if !progress.pinned {
            meta.observed = progress.binding.take();
        }
        progress.binding = if pinned {
            binding
        } else {
            meta.observed.take()
        };
        progress.pinned = pinned;
        progress.github = TicketSnapshot::default();
        meta.dto.progress = Some(SessionProgress {
            step: None,
            ..progress.clone()
        });
        record
            .store
            .save_meta(&meta)
            .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
        record.writes.forget_saved_meta();
        record.observed = meta.observed;
        progress.github = github;
        record.dto.progress = Some(progress.clone());
        record_and_emit(
            &mut record,
            &self.notifications,
            SessionEventKind::ProgressChanged {
                progress: progress.clone(),
            },
        );
        self.visibility_changed();
        Ok(Some(progress))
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
                requests.pins.clear();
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
        if self.wait_loaded().await.is_err() {
            return;
        }
        let timers = Timers::from_config(&config);
        let mut reader = Reader::new(config, shutdown.clone()).ok();
        let mut cache: HashMap<Key, Entry> = HashMap::new();
        let mut waiters = Vec::new();
        loop {
            let (shown, writes, manual, pins) = {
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
                    std::mem::take(&mut requests.pins),
                )
            };
            for pin in pins {
                self.validate_pin(pin, &mut reader, &mut cache, timers, &shutdown)
                    .await;
            }
            let bindings = self.ticket_bindings().await;
            let visible = schedule_ticket_refresh(
                &mut cache,
                &bindings,
                &shown,
                &writes,
                manual,
                &mut waiters,
            );
            let Some(next) = self
                .refresh_due(
                    &mut cache,
                    &mut reader,
                    &visible,
                    &bindings,
                    timers,
                    &shutdown,
                )
                .await
            else {
                return;
            };
            self.publish_snapshots(&mut cache, &bindings).await;
            for (_, done) in waiters.extract_if(.., |(key, done)| {
                done.is_closed() || !bindings.contains_key(key) || !has_pending_ticket(&cache, key)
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

    async fn validate_pin(
        &self,
        mut pin: PinRequest,
        reader: &mut Option<Reader>,
        cache: &mut HashMap<Key, Entry>,
        timers: Timers,
        shutdown: &CancellationToken,
    ) {
        if pin.reply.is_closed() {
            return;
        }
        let mut fresh = Entry::default();
        let limits = reader.as_ref().and_then(|r| r.limits.get(&pin.key.host));
        if limits.is_some_and(|l| l.retry_ms > now_epoch_ms()) {
            let _sent = pin
                .reply
                .send(Err(JsonRpcError::domain_error("GitHub rate limited")));
            return;
        }
        tokio::select! {
        ()=pin.reply.closed()=>return,
        ()=fresh.refresh(reader.as_mut(), &pin.key, timers)=>{}
        }
        if pin.reply.is_closed() || shutdown.is_cancelled() {
            return;
        }
        let result = match fresh.error {
            Some(TicketError::NotFound) => Err(JsonRpcError::new(
                zaino_protocol::UNKNOWN_TICKET,
                "Unknown Ticket",
            )),
            Some(_) => Err(JsonRpcError::domain_error("Ticket validation failed")),
            None => {
                let snapshot = fresh.snapshot(cache).unwrap_or_default();
                let result = self
                    .set_pin(&pin.id, true, Some(pin.binding), snapshot)
                    .await;
                if result.is_ok() {
                    if let Some(old) = cache.remove(&pin.key) {
                        fresh.bound = old.bound;
                    }
                    fresh.bound.insert(pin.id);
                    if let Some(parent) = fresh.parent() {
                        cache
                            .entry(parent.clone())
                            .or_default()
                            .schedule(Trigger::BindingOrManual);
                    }
                    cache.insert(pin.key, fresh);
                }
                result
            }
        };
        let _sent = pin.reply.send(result);
    }

    async fn refresh_due(
        &self,
        cache: &mut HashMap<Key, Entry>,
        reader: &mut Option<Reader>,
        visible: &HashSet<Key>,
        bindings: &Bindings,
        timers: Timers,
        shutdown: &CancellationToken,
    ) -> Option<u64> {
        let mut next = u64::MAX;
        let mut discover = Vec::new();
        // Without a Client, a read for a binding waits, so a Daemon start makes
        // no web request. A read after a Session write still runs.
        let connected = !self.ticket_requests.lock().await.clients.is_empty();
        for (key, entry) in cache.iter_mut() {
            if !connected && entry.pending == Some(Trigger::BindingOrManual) {
                continue;
            }
            let limits = reader.as_ref().and_then(|r| r.limits.get(&key.host));
            let Some(due) = entry.due(visible.contains(key), limits, timers) else {
                continue;
            };
            if due > now_epoch_ms() {
                next = next.min(due);
                continue;
            }
            if shutdown.is_cancelled() {
                return None;
            }
            let old_parent = entry.parent().cloned();
            let trigger = entry.pending.unwrap_or(Trigger::Write);
            entry.refresh(reader.as_mut(), key, timers).await;
            if shutdown.is_cancelled() {
                return None;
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
        Some(next)
    }

    async fn publish_snapshots(&self, cache: &mut HashMap<Key, Entry>, bindings: &Bindings) {
        for (key, sessions) in bindings {
            let Some(entry) = cache.get(key) else {
                continue;
            };
            if entry.pending == Some(Trigger::BindingOrManual) {
                continue;
            }
            let Some(snapshot) = entry.snapshot(cache) else {
                continue;
            };
            if let Some(entry) = cache.get_mut(key) {
                entry.published.clone_from(&snapshot);
            }
            for (_, session) in sessions {
                // Read the log only for a Session that gets an event.
                let stale = |dto: &SessionDto| {
                    self.ticket_key(dto).as_ref() == Some(key)
                        && dto.progress.as_ref().is_some_and(|p| p.github != snapshot)
                };
                if !stale(&session.record.lock().await.dto) {
                    continue;
                }
                let Ok(mut record) = self.loaded(session).await else {
                    continue;
                };
                if !stale(&record.dto) {
                    continue;
                }
                if let Some(progress) = &mut record.dto.progress {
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
    }

    async fn ticket_bindings(&self) -> Bindings {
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
        bindings
    }
}

fn schedule_ticket_refresh(
    cache: &mut HashMap<Key, Entry>,
    bindings: &Bindings,
    shown: &HashSet<String>,
    writes: &HashSet<Key>,
    manual: Vec<(Key, oneshot::Sender<()>)>,
    waiters: &mut Vec<(Key, oneshot::Sender<()>)>,
) -> HashSet<Key> {
    let mut live = HashSet::new();
    let mut visible = HashSet::new();
    let mut forced = HashSet::new();
    for (key, sessions) in bindings {
        let entry = cache.entry(key.clone()).or_default();
        let bound = sessions
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<HashSet<_>>();
        let resources = std::iter::once(key).chain(entry.parent()).cloned();
        if !bound.is_subset(&entry.bound) {
            forced.extend(resources.clone());
        }
        if !bound.is_disjoint(shown) {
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
    visible
}

fn has_pending_ticket(cache: &HashMap<Key, Entry>, key: &Key) -> bool {
    cache.get(key).is_some_and(|entry| {
        entry.pending.is_some()
            || entry
                .parent()
                .and_then(|p| cache.get(p))
                .is_some_and(|parent| parent.pending.is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::{MERGE_MS, TIMER_MS, Timers};
    use crate::session::github::ReaderConfig;

    #[test]
    fn default_timer_constants_match_production_values() {
        assert_eq!(MERGE_MS, 5_000);
        assert_eq!(TIMER_MS, 60_000);
        let timers = Timers::from_config(&ReaderConfig::default());
        assert_eq!(timers.merge_ms, 5_000);
        assert_eq!(timers.timer_ms, 60_000);
    }
}
