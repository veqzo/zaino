//! Reduces main-plan events to a Session Step, both live and during log recovery.

use serde_json::Value;
use zaino_protocol::{SessionEventKind, SessionProgress, SessionStep, StepEntry, StepStatus};

pub(super) fn reduce(progress: &mut Option<SessionProgress>, event: &SessionEventKind) -> bool {
    let SessionEventKind::AgentUpdate { update } = event else {
        return false;
    };
    let Some(entries) = zaino_protocol::main_plan_entries(update) else {
        return false;
    };
    let step = current_step(entries);
    if progress.as_ref().and_then(|p| p.step.as_ref()) == step.as_ref() {
        return false;
    }
    progress.get_or_insert_with(SessionProgress::default).step = step;
    true
}

fn current_step(entries: &[Value]) -> Option<SessionStep> {
    let entries: Vec<_> = entries
        .iter()
        .map(|entry| {
            Some(StepEntry {
                text: entry["content"].as_str()?.to_owned(),
                status: match entry["status"].as_str()? {
                    "completed" => StepStatus::Done,
                    "in_progress" => StepStatus::Current,
                    "pending" => StepStatus::Rest,
                    _ => return None,
                },
            })
        })
        .collect::<Option<_>>()?;
    let index = entries
        .iter()
        .position(|entry| entry.status == StepStatus::Current)?;
    Some(SessionStep {
        position: index + 1,
        count: entries.len(),
        text: entries[index].text.clone(),
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_plan_selects_first_active_entry_and_main_removal_clears_it() {
        let mut progress = None;
        let event = |update| SessionEventKind::AgentUpdate { update };
        assert!(reduce(
            &mut progress,
            &event(json!({"sessionUpdate":"plan","entries":[
                {"content":"First","status":"in_progress"},{"content":"Second","status":"in_progress"}
            ]}))
        ));
        assert_eq!(
            progress
                .as_ref()
                .and_then(|p| p.step.as_ref())
                .map(|s| s.text.as_str()),
            Some("First")
        );
        assert!(!reduce(
            &mut progress,
            &event(json!({"sessionUpdate":"plan_removed","planId":"plan:child"}))
        ));
        assert!(reduce(
            &mut progress,
            &event(json!({"sessionUpdate":"plan_removed","planId":"plan"}))
        ));
        assert!(progress.as_ref().and_then(|p| p.step.as_ref()).is_none());
    }
}
