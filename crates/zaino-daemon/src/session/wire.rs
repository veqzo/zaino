use super::{SessionError, SessionManager};
use zaino_protocol::{
    JsonRpcNotification, MAX_FRAME_SIZE_BYTES, NOTIFY_SESSION_EVENT, SessionDto,
    SessionEventEnvelope, SessionEventKind, SessionSubscribeResult,
};

const FRAME_ENVELOPE_MARGIN: usize = 4 * 1024;
const MIN_EVENT_BUDGET: usize = 16 * 1024;
const WIRE_TRUNCATED_MARKER: &str = " [truncated]";

pub(super) fn encoded_len<T: serde::Serialize>(value: &T) -> Option<usize> {
    serde_json::to_vec(value).ok().map(|b| b.len())
}

pub(super) fn wire_session_event_notification(
    envelope: &SessionEventEnvelope,
) -> Option<JsonRpcNotification> {
    let payload = serde_json::to_value(envelope).ok()?;
    let notification = JsonRpcNotification::new(NOTIFY_SESSION_EVENT, payload);
    if serde_json::to_vec(&notification).is_ok_and(|b| b.len() <= MAX_FRAME_SIZE_BYTES) {
        return Some(notification);
    }
    let mut shortened = envelope.clone();
    let max_bytes = MAX_FRAME_SIZE_BYTES.saturating_sub(FRAME_ENVELOPE_MARGIN);
    truncate_event_for_wire(&mut shortened, max_bytes);
    let payload = serde_json::to_value(&shortened).ok()?;
    Some(JsonRpcNotification::new(NOTIFY_SESSION_EVENT, payload))
}

fn truncate_string_to_json_budget(s: &mut String, max_json_bytes: usize) {
    if encoded_len(s).is_some_and(|n| n <= max_json_bytes) {
        return;
    }
    let marker = WIRE_TRUNCATED_MARKER;
    if max_json_bytes < marker.len() + 2 {
        let trimmed = marker.trim_start();
        if max_json_bytes >= trimmed.len() + 2 {
            s.clear();
            s.push_str(trimmed);
            return;
        }
        let mut target = max_json_bytes.saturating_sub(2);
        loop {
            let cut = s.floor_char_boundary(target);
            s.truncate(cut);
            if target == 0 || encoded_len(s).is_some_and(|n| n <= max_json_bytes) {
                return;
            }
            target /= 2;
        }
    }
    let mut target = max_json_bytes.saturating_sub(marker.len() + 2);
    loop {
        let cut = s.floor_char_boundary(target);
        s.truncate(cut);
        s.push_str(marker);
        if target == 0 || encoded_len(s).is_some_and(|n| n <= max_json_bytes) {
            return;
        }
        s.truncate(cut);
        target /= 2;
    }
}

fn truncate_value_strings(value: &mut serde_json::Value, max_str_json_bytes: usize) {
    match value {
        serde_json::Value::String(s) => truncate_string_to_json_budget(s, max_str_json_bytes),
        serde_json::Value::Array(items) => {
            for item in items {
                truncate_value_strings(item, max_str_json_bytes);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                truncate_value_strings(val, max_str_json_bytes);
            }
        }
        _ => {}
    }
}

fn truncate_progress_for_wire(progress: &mut zaino_protocol::SessionProgress, max_bytes: usize) {
    if encoded_len(progress).is_some_and(|n| n <= max_bytes) {
        return;
    }
    let field_cap = (max_bytes / 4).clamp(64, 512);
    if let Some(ticket) = progress.github.ticket.as_mut() {
        truncate_string_to_json_budget(&mut ticket.title, field_cap);
        if let Some(spec) = ticket.spec.as_mut() {
            truncate_string_to_json_budget(&mut spec.title, field_cap);
        }
    }
    if let Some(step) = progress.step.as_mut() {
        truncate_string_to_json_budget(&mut step.text, field_cap);
        for entry in &mut step.entries {
            truncate_string_to_json_budget(&mut entry.text, field_cap);
        }
    }
    while encoded_len(progress).is_none_or(|n| n > max_bytes) {
        let Some(step) = progress.step.as_mut() else {
            break;
        };
        if step.entries.is_empty() {
            WIRE_TRUNCATED_MARKER
                .trim_start()
                .clone_into(&mut step.text);
            break;
        }
        step.entries.truncate(step.entries.len() / 2);
    }
    if encoded_len(progress).is_none_or(|n| n > max_bytes) {
        progress.github.ticket = None;
    }
    if encoded_len(progress).is_none_or(|n| n > max_bytes) {
        progress.step = None;
    }
}

pub(super) fn truncate_selection_for_wire(
    selection: &mut zaino_protocol::SessionSelection,
    max_bytes: usize,
) {
    if encoded_len(selection).is_some_and(|n| n <= max_bytes) {
        return;
    }
    let field_cap = (max_bytes / 4).clamp(32, 256);
    for opt in &mut selection.available {
        if let Some(desc) = opt.description.as_mut() {
            truncate_string_to_json_budget(desc, field_cap);
        }
    }
    if encoded_len(selection).is_some_and(|n| n <= max_bytes) {
        return;
    }
    if let Some(name) = selection.current_name.as_mut() {
        truncate_string_to_json_budget(name, field_cap);
    }
    for opt in &mut selection.available {
        opt.description = None;
        truncate_string_to_json_budget(&mut opt.name, field_cap);
    }
    if encoded_len(selection).is_some_and(|n| n <= max_bytes) {
        return;
    }
    // Preserve the currently selected option when it fits.
    let current = selection
        .available
        .iter()
        .find(|opt| opt.id == selection.current_id)
        .cloned();
    while !selection.available.is_empty() && encoded_len(selection).is_none_or(|n| n > max_bytes) {
        selection.available.truncate(selection.available.len() / 2);
    }
    if let Some(current_opt) = current
        && !selection
            .available
            .iter()
            .any(|opt| opt.id == current_opt.id)
    {
        selection.available.push(current_opt.clone());
        if encoded_len(selection).is_none_or(|n| n > max_bytes) {
            selection.available = vec![current_opt];
            if encoded_len(selection).is_none_or(|n| n > max_bytes) {
                selection.available.clear();
            }
        }
    }
    if selection.available.is_empty() && encoded_len(selection).is_none_or(|n| n > max_bytes) {
        selection.current_name = None;
    }
    if let Some(last) = selection.available.last_mut() {
        let prev = last.description.take();
        last.description = Some(WIRE_TRUNCATED_MARKER.trim_start().to_owned());
        if encoded_len(selection).is_none_or(|n| n > max_bytes)
            && let Some(last) = selection.available.last_mut()
        {
            last.description = prev;
        }
    }
}

pub(crate) const SESSION_WIRE_BUDGET: usize =
    MAX_FRAME_SIZE_BYTES.saturating_sub(FRAME_ENVELOPE_MARGIN);

/// Shortens display fields of a [`SessionDto`] copy so it fits within `max_bytes`.
///
/// Identifiers and values the Client sends back (`id`, `workspace_id`, `harness`,
/// `lineup_id`, `role`, `state`, `read_only`, `archived`, `policy_rules_unenforced`,
/// `latest_seq`, timestamps, selection `current_id` and option `id`) are never modified.
pub(crate) fn bound_session_for_wire(session: &mut SessionDto, max_bytes: usize) {
    let fits = |s: &SessionDto| encoded_len(s).is_some_and(|n| n <= max_bytes);
    if fits(session) {
        return;
    }
    let field_cap = (max_bytes / 8).clamp(32, 256);
    if let Some(err) = session.error.as_mut() {
        truncate_string_to_json_budget(err, field_cap);
    }
    if let Some(reason) = session.read_only_reason.as_mut() {
        truncate_string_to_json_budget(reason, field_cap);
    }
    if let Some(title) = session.title.as_mut() {
        truncate_string_to_json_budget(title, field_cap);
    }
    if let Some(progress) = session.progress.as_mut() {
        truncate_progress_for_wire(progress, field_cap * 4);
    }
    if let Some(model) = session.model.as_mut() {
        truncate_selection_for_wire(model, field_cap * 4);
    }
    if let Some(mode) = session.mode.as_mut() {
        truncate_selection_for_wire(mode, field_cap * 4);
    }
    if fits(session) {
        return;
    }
    // Shrink progress, model, and mode further step by step before dropping any.
    let mut sub_cap = field_cap * 2;
    loop {
        if let Some(progress) = session.progress.as_mut() {
            truncate_progress_for_wire(progress, sub_cap);
        }
        if let Some(model) = session.model.as_mut() {
            truncate_selection_for_wire(model, sub_cap);
        }
        if let Some(mode) = session.mode.as_mut() {
            truncate_selection_for_wire(mode, sub_cap);
        }
        if fits(session) {
            return;
        }
        if sub_cap == 0 {
            break;
        }
        sub_cap /= 2;
    }
    // Drop progress before selections so model/mode current_id survive when possible.
    session.progress = None;
    if fits(session) {
        return;
    }
    let marker = WIRE_TRUNCATED_MARKER.trim_start();
    for field in [
        session.error.as_mut(),
        session.read_only_reason.as_mut(),
        session.title.as_mut(),
    ]
    .into_iter()
    .flatten()
    {
        if field.len() > marker.len() {
            marker.clone_into(field);
        }
    }
    if fits(session) {
        return;
    }
    session.mode = None;
    if fits(session) {
        return;
    }
    session.model = None;
    if fits(session) {
        return;
    }
    session.error = None;
    session.read_only_reason = None;
    session.title = None;
}

/// Bounds a list of [`SessionDto`] wire copies to fit within `max_bytes`.
///
/// Uses water-filling so records that fit under the cap stay untouched and
/// their unused budget goes to larger records. Records that cannot shrink to
/// the cap are accounted for at their actual size so the remaining records
/// receive a smaller cap. Session entries are never dropped.
pub(crate) fn bound_sessions_for_wire(sessions: &mut [SessionDto], max_bytes: usize) {
    if sessions.is_empty() {
        return;
    }
    let overhead = 2usize.saturating_add(sessions.len().saturating_sub(1));
    let budget = max_bytes.saturating_sub(overhead);
    let mut sizes: Vec<usize> = sessions
        .iter()
        .map(|s| encoded_len(s).unwrap_or(usize::MAX / 4))
        .collect();
    let total = |sizes: &[usize]| -> usize {
        sizes
            .iter()
            .copied()
            .fold(0usize, usize::saturating_add)
            .saturating_add(overhead)
    };
    if total(&sizes) <= max_bytes {
        return;
    }
    let mut fixed = vec![false; sessions.len()];
    let mut sorted = Vec::with_capacity(sessions.len());
    loop {
        let mut remaining = budget;
        sorted.clear();
        for (i, &size) in sizes.iter().enumerate() {
            if fixed[i] {
                remaining = remaining.saturating_sub(size);
            } else {
                sorted.push(size);
            }
        }
        if sorted.is_empty() {
            break;
        }
        sorted.sort_unstable();
        let mut left = sorted.len();
        let mut cap = 0usize;
        for &size in &sorted {
            let share = remaining / left;
            if size <= share {
                remaining = remaining.saturating_sub(size);
                left -= 1;
            } else {
                cap = share;
                break;
            }
        }
        if left == 0 {
            break;
        }
        let mut changed = false;
        let mut newly_fixed = false;
        for (i, session) in sessions.iter_mut().enumerate() {
            if fixed[i] || sizes[i] <= cap {
                continue;
            }
            let prev = sizes[i];
            bound_session_for_wire(session, cap);
            let next = encoded_len(session).unwrap_or(usize::MAX / 4);
            sizes[i] = next;
            if next < prev {
                changed = true;
            }
            if next > cap {
                fixed[i] = true;
                newly_fixed = true;
            }
        }
        if total(&sizes) <= max_bytes || (!changed && !newly_fixed) {
            break;
        }
    }
}

fn bound_subscribe_base(
    session: &mut SessionDto,
    effective_config: &mut Option<zaino_protocol::SessionEffectiveConfig>,
    latest_seq: u64,
    max_base_bytes: usize,
) {
    let fits = |session: &SessionDto,
                effective_config: &Option<zaino_protocol::SessionEffectiveConfig>| {
        let base = SessionSubscribeResult {
            effective_config: effective_config.clone(),
            session: session.clone(),
            events: Vec::new(),
            latest_seq,
            has_more: true,
        };
        encoded_len(&base).is_some_and(|n| n <= max_base_bytes)
    };
    if fits(session, effective_config) {
        return;
    }
    if let Some(cfg) = effective_config.as_mut() {
        while !cfg.rows.is_empty() && !fits(session, &Some(cfg.clone())) {
            cfg.rows.truncate(cfg.rows.len() / 2);
        }
        if !fits(session, &Some(cfg.clone())) {
            *effective_config = None;
        }
    }
    if fits(session, effective_config) {
        return;
    }
    let wrapper_bytes = encoded_len(&SessionSubscribeResult {
        effective_config: effective_config.clone(),
        session: session.clone(),
        events: Vec::new(),
        latest_seq,
        has_more: true,
    })
    .unwrap_or(0)
    .saturating_sub(encoded_len(session).unwrap_or(0));
    bound_session_for_wire(session, max_base_bytes.saturating_sub(wrapper_bytes));
}

pub(super) fn truncate_event_for_wire(envelope: &mut SessionEventEnvelope, max_bytes: usize) {
    let fits = |env: &SessionEventEnvelope| encoded_len(env).is_some_and(|n| n <= max_bytes);
    if fits(envelope) {
        return;
    }
    let text_budget = max_bytes.saturating_sub(1024);
    match &mut envelope.event {
        SessionEventKind::PromptSubmitted { text, .. }
        | SessionEventKind::QueuedPromptFailed { text, .. }
        | SessionEventKind::ChildResultSubmitted { text, .. }
        | SessionEventKind::AgentMessageChunk { text }
        | SessionEventKind::TurnCompleted { stop_reason: text }
        | SessionEventKind::PermissionRequested { title: text, .. } => {
            truncate_string_to_json_budget(text, text_budget);
        }
        SessionEventKind::PermissionResolved { .. } | SessionEventKind::AgentView { .. } => {}
        SessionEventKind::AgentImageAttached { caption, name, .. } => {
            if let Some(caption) = caption {
                truncate_string_to_json_budget(caption, text_budget / 2);
            }
            truncate_string_to_json_budget(name, text_budget / 2);
        }
        SessionEventKind::StateChanged { reason, error, .. } => {
            let half = text_budget / 2;
            if let Some(reason) = reason {
                truncate_string_to_json_budget(reason, half);
            }
            if let Some(error) = error {
                truncate_string_to_json_budget(error, half);
            }
        }
        SessionEventKind::ProgressChanged { progress } => {
            truncate_progress_for_wire(progress, text_budget);
            if progress.step.is_none() {
                progress.step = Some(zaino_protocol::SessionStep {
                    position: 0,
                    count: 0,
                    text: WIRE_TRUNCATED_MARKER.trim_start().to_owned(),
                    entries: Vec::new(),
                });
            }
        }
        SessionEventKind::ModelModeChanged { model, mode } => {
            let half = text_budget / 2;
            for selection in [model.as_mut(), mode.as_mut()].into_iter().flatten() {
                truncate_selection_for_wire(selection, half);
            }
        }
        SessionEventKind::AgentUpdate { update } => {
            let mut cap = max_bytes / 2;
            while cap >= 64 {
                truncate_value_strings(update, cap);
                if encoded_len(update).is_some_and(|n| n <= text_budget) {
                    return;
                }
                cap /= 2;
            }
            // Fallback for updates with huge structure (e.g. many tiny items).
            // Never modify identifier keys (`sessionUpdate`, `toolCallId`).
            let mut minimal = serde_json::Map::new();
            let key_cap = (max_bytes.saturating_sub(512) / 4).min(256);
            if let Some(obj) = update.as_object() {
                for key in ["sessionUpdate", "toolCallId"] {
                    if let Some(val) = obj.get(key) {
                        minimal.insert(key.to_owned(), val.clone());
                    }
                }
                for key in ["title", "status"] {
                    if let Some(val) = obj.get(key) {
                        let mut kept = val.clone();
                        truncate_value_strings(&mut kept, key_cap);
                        minimal.insert(key.to_owned(), kept);
                    }
                }
            }
            minimal.insert(
                "rawOutput".to_owned(),
                serde_json::Value::String(WIRE_TRUNCATED_MARKER.trim_start().to_owned()),
            );
            *update = serde_json::Value::Object(minimal);
        }
    }
    if !fits(envelope)
        && let SessionEventKind::PermissionRequested {
            title,
            policy_files,
            options,
            ..
        } = &mut envelope.event
    {
        policy_files.clear();
        truncate_string_to_json_budget(title, (text_budget / 2).min(256));
        for opt in options.iter_mut() {
            truncate_string_to_json_budget(&mut opt.name, 256);
        }
    }
    while !fits(envelope) {
        let SessionEventKind::PermissionRequested { options, .. } = &mut envelope.event else {
            break;
        };
        if options.is_empty() {
            break;
        }
        options.truncate(options.len() / 2);
    }
}

impl SessionManager {
    /// Returns Session metadata and one page of events strictly after `after_seq`
    /// that fits within [`MAX_FRAME_SIZE_BYTES`].
    pub(crate) async fn subscribe(
        &self,
        session_id: &str,
        after_seq: Option<u64>,
    ) -> Result<SessionSubscribeResult, SessionError> {
        let entry = self.lookup(session_id).await?;
        let mut guard = self.load(&entry).await;
        let min_seq = after_seq.unwrap_or(0);
        let harness = guard.harness;
        // A damaged log sends no events. `session.error` says why.
        let events = match self.events(&mut guard).await {
            Err(SessionError::DamagedHistory { .. }) => Vec::new(),
            read => read?,
        };
        let mut session = guard.presented();
        let latest_seq = guard.dto.latest_seq;
        let mut effective_config = guard.effective_config.clone();
        // Reserve headroom for the JSON-RPC response wrapper, legacy event
        // adaptation, and at least one (possibly truncated) event per page.
        let wire_budget = MAX_FRAME_SIZE_BYTES.saturating_sub(FRAME_ENVELOPE_MARGIN);
        let max_base_bytes = wire_budget.saturating_sub(MIN_EVENT_BUDGET);
        bound_subscribe_base(
            &mut session,
            &mut effective_config,
            latest_seq,
            max_base_bytes,
        );
        let base = SessionSubscribeResult {
            effective_config: effective_config.clone(),
            session: session.clone(),
            events: Vec::new(),
            latest_seq,
            has_more: true,
        };
        let base_bytes = encoded_len(&base).unwrap_or(0);
        let budget = wire_budget.saturating_sub(base_bytes);

        let mut page = Vec::new();
        let mut used_bytes: usize = 0;
        let mut has_more = false;
        let mut iter = events.into_iter().filter(|ev| ev.seq > min_seq);
        while let Some(mut envelope) = iter.next() {
            // Old persisted updates may predate adapter normalization. Normalize
            // replay copies without rewriting the stored event log.
            if let Some(harness) = harness
                && let SessionEventKind::AgentUpdate { update } = &mut envelope.event
            {
                harness.normalize_acp_update(update);
            }
            let event_bytes = encoded_len(&envelope).unwrap_or(0);
            if event_bytes > budget {
                if !page.is_empty() {
                    has_more = true;
                    break;
                }
                truncate_event_for_wire(&mut envelope, budget);
                page.push(envelope);
                has_more = iter.next().is_some();
                break;
            }
            let separator = usize::from(!page.is_empty());
            if used_bytes + separator + event_bytes > budget {
                has_more = true;
                break;
            }
            used_bytes += separator + event_bytes;
            page.push(envelope);
        }
        let mut result = SessionSubscribeResult {
            effective_config,
            session,
            events: page,
            latest_seq,
            has_more,
        };
        while result.events.len() > 1 && encoded_len(&result).is_none_or(|n| n > wire_budget) {
            result.events.pop();
            result.has_more = true;
        }
        Ok(result)
    }
}
