use super::acp::SelectionKind;

use super::{SessionError, SessionManager, SessionRecord, record_and_emit};
use crate::notify::Notifier;
use serde_json::Value;
use zaino_harness::Harness;
use zaino_protocol::{SessionDto, SessionEventKind, SessionSelection};

pub(super) fn normalize_mode_selection(harness: Option<Harness>, selection: &mut SessionSelection) {
    let Some(harness) = harness else {
        return;
    };
    for option in &mut selection.available {
        let label = harness.mode_label(&option.id, &option.name).to_owned();
        option.name = label;
    }
    if let Some(current_name) = &mut selection.current_name {
        *current_name = harness
            .mode_label(&selection.current_id, current_name)
            .to_owned();
    } else if harness.is_asking_mode(&selection.current_id) {
        selection.current_name = Some(zaino_harness::ASKING_MODE_LABEL.to_owned());
    }
}

pub(super) fn apply_mode_labels(record: &mut SessionRecord) {
    let harness = record.harness;
    if let Some(mode) = record.dto.mode.as_mut() {
        normalize_mode_selection(harness, mode);
    }
}

// Retain the last known ID when a live connection stops advertising a choice.
pub(super) fn apply_advertisement(record: &mut SessionRecord, result: &Value) -> bool {
    let mut changed = false;
    record.config_options.clear();
    for kind in SelectionKind::ALL {
        bump_selection_report(record, kind);
        let mut advertised = if result["configOptions"].is_array() {
            kind.config_option(&result["configOptions"])
                .map(|(id, selection)| {
                    record.config_options.insert(kind, id);
                    selection
                })
        } else {
            kind.advertised(result)
        };
        if kind == SelectionKind::Mode
            && let Some(advertised) = advertised.as_mut()
        {
            normalize_mode_selection(record.harness, advertised);
        }
        let current = selection_mut(&mut record.dto, kind);
        if let Some(advertised) = advertised {
            changed |= current.as_ref() != Some(&advertised);
            *current = Some(advertised);
        } else if let Some(current) = current {
            changed |= !current.available.is_empty();
            current.available.clear();
        }
    }
    changed
}

fn selection_mut(dto: &mut SessionDto, kind: SelectionKind) -> &mut Option<SessionSelection> {
    match kind {
        SelectionKind::Model => &mut dto.model,
        SelectionKind::Mode => &mut dto.mode,
    }
}

fn selection(dto: &SessionDto, kind: SelectionKind) -> Option<&SessionSelection> {
    match kind {
        SelectionKind::Model => dto.model.as_ref(),
        SelectionKind::Mode => dto.mode.as_ref(),
    }
}

fn bump_selection_report(record: &mut SessionRecord, kind: SelectionKind) {
    *record.selection_reports.entry(kind).or_insert(0) += 1;
}

pub(super) fn update_selection(
    record: &mut SessionRecord,
    notifications: &Notifier,
    kind: SelectionKind,
    id: &str,
) {
    bump_selection_report(record, kind);
    let harness = record.harness;
    let selection = selection_mut(&mut record.dto, kind);
    if selection
        .as_ref()
        .is_some_and(|value| value.current_id == id)
    {
        return;
    }
    if let Some(selection) = selection {
        id.clone_into(&mut selection.current_id);
        selection.current_name = selection
            .available
            .iter()
            .find(|option| option.id == id)
            .map(|option| option.name.clone());
        if kind == SelectionKind::Mode {
            normalize_mode_selection(harness, selection);
        }
    } else {
        let mut created = SessionSelection {
            current_id: id.to_owned(),
            current_name: None,
            available: Vec::new(),
        };
        if kind == SelectionKind::Mode {
            normalize_mode_selection(harness, &mut created);
        }
        *selection = Some(created);
    }
    emit_selections(record, notifications);
}

pub(super) fn clear_live_selections(record: &mut SessionRecord, notifications: &Notifier) {
    let mut changed = false;
    for selection in [&mut record.dto.model, &mut record.dto.mode]
        .into_iter()
        .flatten()
    {
        changed |= !selection.available.is_empty();
        selection.available.clear();
    }
    if changed {
        emit_selections(record, notifications);
    }
}

pub(super) fn emit_selections(record: &mut SessionRecord, notifications: &Notifier) {
    let event = SessionEventKind::ModelModeChanged {
        model: record.dto.model.clone(),
        mode: record.dto.mode.clone(),
    };
    record_and_emit(record, notifications, event);
}

impl SessionManager {
    pub(super) async fn apply_and_publish_advertisement(
        &self,
        record: &mut SessionRecord,
        advertised: &serde_json::Value,
    ) -> bool {
        apply_advertisement(record, advertised) && self.publish_advertisement(record).await
    }

    pub(super) async fn publish_advertisement(&self, record: &mut SessionRecord) -> bool {
        let changed = self.cache_advertisement(record).await;
        emit_selections(record, &self.notifications);
        changed
    }

    pub(super) async fn cache_advertisement(&self, record: &SessionRecord) -> bool {
        if let Some(model) = &record.dto.model {
            let ids: Vec<_> = model
                .available
                .iter()
                .map(|option| option.id.as_str())
                .collect();
            if let Some(models) = record.harness.map_or_else(
                || zaino_harness::acp_models(&ids),
                |harness| harness.model_catalog(&ids),
            ) && super::wire::encoded_len(&models).is_some_and(|size| size <= 32 * 1024)
            {
                return self.cache_models(&record.dto.harness, models).await;
            }
        }
        false
    }

    /// Switches an advertised choice on a live ACP Session.
    pub(crate) async fn switch_selection(
        &self,
        session_id: &str,
        kind: SelectionKind,
        id: String,
    ) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        let _lifecycle = entry.lifecycle.lock().await;
        let (acp, agent_session_id, config_id, reported_before) = {
            let mut record = entry.record.lock().await;
            if record.dto.archived {
                return Err(SessionError::Archived {
                    id: session_id.to_owned(),
                });
            }
            if record.unattended.is_some() && record.active_turn.is_some() {
                return Err(SessionError::Busy {
                    id: session_id.to_owned(),
                    state: record.dto.state,
                });
            }
            let (Some(acp), Some(agent_session_id)) =
                (record.acp.clone(), record.agent_session_id.clone())
            else {
                return Err(SessionError::NotRunning {
                    id: session_id.to_owned(),
                });
            };
            let advertised = selection_mut(&mut record.dto, kind)
                .as_ref()
                .is_some_and(|selection| selection.available.iter().any(|option| option.id == id));
            if !advertised {
                return Err(SessionError::SelectionNotAdvertised(kind.name()));
            }
            (
                acp,
                agent_session_id,
                record.config_options.get(&kind).cloned(),
                record.selection_reports.get(&kind).copied().unwrap_or(0),
            )
        };
        let dto = acp
            .switch_selection(
                &agent_session_id,
                kind,
                id.clone(),
                config_id,
                reported_before,
            )
            .await?;
        let reported = selection(&dto, kind).map(|selection| selection.current_id.clone());
        if let Some(reported) = reported
            && reported != id
        {
            return Err(SessionError::SelectionMismatch {
                kind: kind.name(),
                requested: id,
                reported,
            });
        }
        if kind == SelectionKind::Mode {
            let mut record = entry.record.lock().await;
            if record.restore_mode.take().is_some() {
                record.save_meta("failed to persist user mode");
            }
        }
        Ok(dto)
    }
}
