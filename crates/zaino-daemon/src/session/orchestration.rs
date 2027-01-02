use super::prompts::PromptSource;
use super::{ChildSlotGuard, SessionError, SessionManager};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use subtle::ConstantTimeEq as _;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zaino_protocol::{SessionDto, SessionEventEnvelope, SessionEventKind, SessionStateKind};

pub(super) const MAX_CHILDREN: usize = 4;
pub(super) const MAX_MCP_SESSIONS: usize = 16;
pub(super) const MAX_DEPTH: usize = 3;
pub(super) fn check_limits(
    children: usize,
    total: usize,
    depth: usize,
) -> Result<(), &'static str> {
    if depth >= MAX_DEPTH {
        return Err("Session depth limit reached");
    }
    if children >= MAX_CHILDREN {
        return Err("Child Session limit reached. Archive a child first.");
    }
    if total >= MAX_MCP_SESSIONS {
        return Err("Global MCP Session limit reached");
    }
    Ok(())
}

pub(super) const RESULT_LIMIT: usize = 64 * 1024;

pub(super) fn bounded_result<'a>(
    chunks: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> String {
    const MARKER: &str = " [truncated]";
    let mut output = String::new();
    for chunk in chunks {
        let remaining = limit - output.len();
        if chunk.len() > remaining {
            output.push_str(&chunk[..chunk.floor_char_boundary(remaining)]);
            output.truncate(output.floor_char_boundary(limit - MARKER.len()));
            output.push_str(MARKER);
            break;
        }
        output.push_str(chunk);
    }
    output
}

pub(super) fn child_result(id: &str, turn: u64, text: &str) -> String {
    const END: &str = "\n</child_result>";
    let start = format!("<child_result session=\"{id}\" turn=\"{turn}\" untrusted>\n");
    // Quote the body on one line. Embedded line breaks cannot introduce
    // forged headers, and no literal or lookalike angle tag can close the block early.
    let quoted = format!("{text:?}")
        .replace(
            [
                '<', '\u{FF1C}', '\u{FE64}', '\u{2039}', '\u{3008}', '\u{27E8}', '\u{2329}',
            ],
            "&lt;",
        )
        .replace(
            [
                '>', '\u{FF1E}', '\u{FE65}', '\u{203A}', '\u{3009}', '\u{27E9}', '\u{232A}',
            ],
            "&gt;",
        );
    let body = bounded_result([quoted.as_str()], RESULT_LIMIT - start.len() - END.len());
    format!("{start}{body}{END}")
}

fn last_result(events: &[SessionEventEnvelope]) -> Option<String> {
    let end = events
        .iter()
        .rposition(|ev| matches!(ev.event, SessionEventKind::TurnCompleted { .. }))?;
    let start = events[..end].iter().rposition(|ev| {
        matches!(
            ev.event,
            SessionEventKind::PromptSubmitted { .. }
                | SessionEventKind::ChildResultSubmitted { .. }
        )
    })?;
    Some(bounded_result(
        events[start..end].iter().filter_map(|ev| match &ev.event {
            SessionEventKind::AgentMessageChunk { text } => Some(text.as_str()),
            _ => None,
        }),
        RESULT_LIMIT,
    ))
}

impl SessionManager {
    pub(crate) async fn session_root(&self, id: &str) -> Option<String> {
        let mut current = id.to_owned();
        for _ in 0..=MAX_DEPTH {
            let entry = self.lookup(&current).await.ok()?;
            let Some(parent) = entry.record.lock().await.parent_id.clone() else {
                return Some(current);
            };
            current = parent;
        }
        None
    }

    pub(super) async fn session_tree(&self, session_id: &str) -> Vec<String> {
        let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
        let mut children = HashMap::<String, Vec<String>>::new();
        for entry in entries {
            let record = entry.record.lock().await;
            if !record.dto.archived
                && let Some(parent) = &record.parent_id
            {
                children
                    .entry(parent.clone())
                    .or_default()
                    .push(record.dto.id.clone());
            }
        }
        let mut tree = vec![session_id.to_owned()];
        let mut index = 0;
        while index < tree.len() {
            if let Some(ids) = children.remove(&tree[index]) {
                tree.extend(ids);
            }
            index += 1;
        }
        tree
    }

    pub(super) fn release_child_slot(&self, id: u64) {
        self.reserved_children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }

    /// Reserves a child slot under the tree lock so concurrent `create_session`
    /// calls cannot exceed limits without holding the tree lock during Harness spawn.
    pub(crate) async fn reserve_child_slot(
        self: &Arc<Self>,
        parent: &str,
    ) -> Result<ChildSlotGuard, &'static str> {
        if self.wait_loaded().await.is_err() {
            return Err("Session list is not available");
        }
        let _tree = self.tree.lock().await;
        let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
        let mut parents = HashMap::new();
        for entry in entries {
            let record = entry.record.lock().await;
            if !record.dto.archived
                && let Some(id) = &record.parent_id
            {
                parents.insert(record.dto.id.clone(), id.clone());
            }
        }
        let mut depth = 0;
        let mut current = parent;
        while let Some(next) = parents.get(current) {
            depth += 1;
            if depth >= MAX_DEPTH {
                break;
            }
            current = next;
        }
        let id = {
            let mut reserved = self
                .reserved_children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let reserved_for_parent = reserved.values().filter(|id| *id == parent).count();
            let children =
                parents.values().filter(|id| *id == parent).count() + reserved_for_parent;
            let total = parents.len() + reserved.len();
            check_limits(children, total, depth)?;
            let id = self.next_reservation_seq.fetch_add(1, Ordering::Relaxed);
            reserved.insert(id, parent.to_owned());
            id
        };
        Ok(ChildSlotGuard {
            sessions: Arc::clone(self),
            id,
            released: false,
        })
    }

    /// One consumer serializes deliveries. If a parent is busy, its turn
    /// completion wakes this loop again. Never hold both Session locks.
    pub(crate) async fn forward_results(
        self: Arc<Self>,
        shutdown: CancellationToken,
        result_mode: impl AsyncFn(&super::Run, Weak<CancellationToken>) -> Option<String>,
    ) {
        let turns = TaskTracker::new();
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {}
            () = self.deliver_results(&turns, result_mode) => {}
        }
        // Submitted results have a durable receipt and will not be sent again.
        turns.close();
        if tokio::time::timeout(super::turns::CANCEL_GRACE_TIME, turns.wait())
            .await
            .is_err()
        {
            tracing::warn!("Child result turns did not finish before shutdown");
        }
    }

    async fn deliver_results(
        self: &Arc<Self>,
        turns: &TaskTracker,
        result_mode: impl AsyncFn(&super::Run, Weak<CancellationToken>) -> Option<String>,
    ) {
        if self.wait_loaded().await.is_err() {
            return;
        }
        self.result_ready.notify_one();
        loop {
            self.result_ready.notified().await;
            let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
            for entry in entries {
                self.forward_next_result(&entry, turns, &result_mode).await;
            }
        }
    }

    async fn forward_next_result(
        self: &Arc<Self>,
        entry: &super::SessionEntry,
        turns: &TaskTracker,
        result_mode: &impl AsyncFn(&super::Run, Weak<CancellationToken>) -> Option<String>,
    ) {
        let (parent, session_id, turn, message, mut run) = {
            let mut guard = entry.record.lock().await;
            let Some(receipt) = guard.pending_results.front().cloned() else {
                return;
            };
            let (seq, run) = match receipt {
                super::PendingResult::Interactive(seq) => (seq, None),
                super::PendingResult::Unattended { seq, run } => (seq, Some(run)),
            };
            let Some(parent) = guard.parent_id.clone() else {
                return;
            };
            let Ok(events) = self.events(&mut guard).await else {
                return;
            };
            let end = events.partition_point(|event| event.seq <= seq);
            if !events[..end].last().is_some_and(|ev| {
                ev.seq == seq && matches!(ev.event, SessionEventKind::TurnCompleted { .. })
            }) {
                return;
            }
            let Some(text) = last_result(&events[..end]) else {
                return;
            };
            (
                parent,
                guard.dto.id.clone(),
                seq,
                child_result(&guard.dto.id, seq, &text),
                run,
            )
        };
        // A restart may fall between recording the parent's message
        // and clearing the child's pending turn.
        let Ok(target) = self.lookup(&parent).await else {
            return;
        };
        let delivered = {
            let mut target = target.record.lock().await;
            // A busy parent wakes this loop at its turn end. Do not read its log now.
            if matches!(
                target.dto.state,
                SessionStateKind::Running
                    | SessionStateKind::WaitingForReply
                    | SessionStateKind::NeedsYou
            ) && !target.dto.archived
            {
                return;
            }
            // An archived parent takes no result, so the turn retires
            // without a read. A damaged parent log keeps it pending.
            if target.dto.archived {
                true
            } else {
                let Ok(events) = self.events(&mut target).await else {
                    return;
                };
                events.iter().rev().any(|ev| {
                            matches!(&ev.event, SessionEventKind::ChildResultSubmitted { session_id: id, turn: seq, .. } if id == &session_id && *seq == turn)
                        })
            }
        };
        if !delivered {
            let cancel = Arc::new(CancellationToken::new());
            if let Some(origin) = &mut run {
                origin.mode = result_mode(origin, Arc::downgrade(&cancel)).await;
            }
            let source = PromptSource::Child {
                session_id,
                turn,
                run,
            };
            match self.submit_wake(&parent, message, source, cancel).await {
                Ok((_, Some(task))) => {
                    turns.spawn(task);
                }
                // A terminal refusal retires the pending turn just like delivery.
                Ok((_, None))
                | Err(
                    SessionError::Archived { .. }
                    | SessionError::ReadOnly { .. }
                    | SessionError::UnattendedRefused(_),
                ) => {}
                Err(SessionError::StartCancelled) => {
                    // The trigger expired or was deleted before submission. Retry in the default mode.
                    self.result_ready.notify_one();
                    return;
                }
                Err(SessionError::Busy { .. }) => return,
                Err(_) => {
                    tracing::warn!(%parent,"cannot deliver Session result");
                    return;
                }
            }
        }
        let mut child = entry.record.lock().await;
        child.pending_results.pop_front();
        child.save_meta("cannot save Session delivery receipt");
        if !child.pending_results.is_empty() {
            self.result_ready.notify_one();
        }
    }

    pub(crate) async fn owns_child(&self, parent: &str, id: &str) -> bool {
        let Ok(entry) = self.lookup(id).await else {
            return false;
        };
        entry.record.lock().await.parent_id.as_deref() == Some(parent)
    }

    pub(crate) async fn snapshot(&self, id: &str) -> Result<Value, SessionError> {
        let entry = self.lookup(id).await?;
        let mut guard = self.load(&entry).await;
        let last = match self.events(&mut guard).await {
            Err(SessionError::DamagedHistory { .. }) => None,
            read => last_result(&read?),
        };
        let mut result = serde_json::json!(guard.presented());
        result["last_result"] = serde_json::json!(last);
        Ok(result)
    }

    pub(crate) async fn render_view(&self, session_id: &str, view: Value) -> Result<(), String> {
        let entry = self.lookup(session_id).await.map_err(|e| e.to_string())?;
        let mut guard = entry.record.lock().await;
        if guard.dto.archived || guard.archiving {
            return Err("Session is archived or archiving.".into());
        }
        super::record_and_emit(
            &mut guard,
            &self.notifications,
            SessionEventKind::AgentView { view },
        );
        Ok(())
    }
    pub(crate) async fn attach_image(
        &self,
        session_id: &str,
        raw_path: String,
        raw_name: Option<String>,
        raw_caption: Option<String>,
    ) -> Result<Value, String> {
        let entry = self
            .lookup(session_id)
            .await
            .map_err(|err| err.to_string())?;
        let session_dir = self.store.session_dir(session_id);
        let inspected = tokio::task::spawn_blocking(move || {
            let inspected = super::images::inspect_image_file(
                &raw_path,
                raw_name.as_deref(),
                raw_caption.as_deref(),
            )?;

            Ok::<_, super::images::ImageError>(inspected)
        })
        .await
        .map_err(|_| "Image inspection task failed.".to_owned())?
        .map_err(|err| err.to_string())?;
        let mut guard = entry.record.lock().await;
        if guard.dto.archived || guard.archiving {
            return Err("Session is archived or archiving.".into());
        }
        let inspected = tokio::task::spawn_blocking(move || {
            super::images::store_session_image(&session_dir, &inspected)?;
            Ok::<_, super::images::ImageError>(inspected)
        })
        .await
        .map_err(|_| "Image storage task failed.".to_owned())?
        .map_err(|err| err.to_string())?;
        let byte_len = inspected.bytes.len() as u64;
        let response = serde_json::json!({
            "image_id": inspected.image_id,
            "name": inspected.name,
            "caption": inspected.caption,
            "media_type": inspected.media_type,
            "width": inspected.width,
            "height": inspected.height,
            "byte_len": byte_len,
        });
        let event = SessionEventKind::AgentImageAttached {
            image_id: inspected.image_id,
            name: inspected.name,
            caption: inspected.caption,
            media_type: inspected.media_type,
            width: inspected.width,
            height: inspected.height,
            byte_len,
        };
        super::record_and_emit(&mut guard, &self.notifications, event);
        Ok(response)
    }

    pub(crate) async fn read_image(
        &self,
        params: &zaino_protocol::SessionImageReadParams,
    ) -> Result<zaino_protocol::SessionImageReadResult, String> {
        if self.wait_loaded().await.is_err() {
            return Err("Session list is not available.".to_owned());
        }
        let _entry = self
            .lookup(&params.session_id)
            .await
            .map_err(|err| err.to_string())?;
        let session_dir = self.store.session_dir(&params.session_id);
        let image_id = params.image_id.clone();
        let offset = params.offset;
        let length = params.length;
        tokio::task::spawn_blocking(move || {
            super::images::read_session_image_chunk(&session_dir, &image_id, offset, length)
        })
        .await
        .map_err(|_| "Image read task failed.".to_owned())?
        .map_err(|err| err.to_string())
    }

    pub(crate) async fn caller_has_orchestration(&self, authorization: &str) -> Option<bool> {
        if self.wait_loaded().await.is_err() {
            return None;
        }
        let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
        for entry in entries {
            let record = entry.record.lock().await;
            if !record.dto.archived
                && !record.archiving
                && record.acp.is_some()
                && record.authorization.as_ref().is_some_and(|expected| {
                    bool::from(expected.as_bytes().ct_eq(authorization.as_bytes()))
                })
            {
                return Some(record.orchestration);
            }
        }
        None
    }

    pub(crate) async fn caller(
        &self,
        authorization: &str,
    ) -> Option<(
        SessionDto,
        Option<super::Run>,
        Arc<tokio::sync::Semaphore>,
        tokio_util::sync::CancellationToken,
    )> {
        if self.wait_loaded().await.is_err() {
            return None;
        }
        let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
        for entry in entries {
            let record = entry.record.lock().await;
            if !record.dto.archived
                && !record.archiving
                && record.acp.is_some()
                && record.authorization.as_ref().is_some_and(|expected| {
                    bool::from(expected.as_bytes().ct_eq(authorization.as_bytes()))
                })
            {
                return Some((
                    record.dto.clone(),
                    record
                        .unattended
                        .as_ref()
                        .map(|context| context.run.clone()),
                    entry.calls.clone(),
                    entry.cancel.clone(),
                ));
            }
        }
        None
    }
}
