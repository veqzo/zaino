//! One cache per running Daemon. Binding changes wake the worker. Requests run
//! without a Session lock, and publication checks the binding again.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{SessionDto, SessionEventKind, TicketError, TicketSnapshot};

use super::github::{Key, Reader, ReaderConfig};
use super::{SessionEntry, SessionManager, now_epoch_ms, record_and_emit};

#[derive(Default)]
struct Entry {
    bound: HashSet<String>,
    snapshot: TicketSnapshot,
}

impl Entry {
    async fn refresh(&mut self, reader: Option<&mut Reader>, key: &Key) {
        let result = if let Some(reader) = reader {
            reader.refresh(key).await
        } else {
            Err(TicketError::Network)
        };
        let snapshot = &mut self.snapshot;
        match result {
            Ok(ticket) => {
                *snapshot = TicketSnapshot {
                    ticket: Some(ticket),
                    last_updated_ms: Some(now_epoch_ms()),
                    ..Default::default()
                }
            }
            Err(err) => {
                if err == TicketError::NotFound {
                    *snapshot = TicketSnapshot::default();
                }
                snapshot.stale = snapshot.ticket.is_some();
                snapshot.error_reason = Some(err);
            }
        }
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

    /// Reconcile both restored and live bindings through the same refresh path.
    pub(crate) async fn read_tickets(&self, config: ReaderConfig, shutdown: CancellationToken) {
        let mut reader = Reader::new(config, shutdown.clone()).ok();
        let mut cache: HashMap<Key, Entry> = HashMap::new();
        loop {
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
            cache.retain(|key, _| bindings.contains_key(key));
            for (key, sessions) in bindings {
                let entry = cache.entry(key.clone()).or_default();
                let bound: HashSet<_> = sessions.iter().map(|(id, _)| id.clone()).collect();
                let refresh = !bound.is_subset(&entry.bound);
                entry.bound = bound;
                if !refresh {
                    continue;
                }
                if shutdown.is_cancelled() {
                    return;
                }
                entry.refresh(reader.as_mut(), &key).await;
                if shutdown.is_cancelled() {
                    return;
                }
                for (_, session) in sessions {
                    let mut record = session.record.lock().await;
                    if self.ticket_key(&record.dto).as_ref() != Some(&key) {
                        continue;
                    }
                    if let Some(progress) = &mut record.dto.progress {
                        progress.github.clone_from(&entry.snapshot);
                        let progress = progress.clone();
                        record_and_emit(
                            &mut record,
                            &self.notifications,
                            SessionEventKind::ProgressChanged { progress },
                        );
                    }
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.ticket_bindings_changed.notified() => {}
            }
        }
    }
}
