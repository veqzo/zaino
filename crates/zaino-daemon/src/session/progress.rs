//! Derives Session Progress from start signals and main-plan events.

use serde_json::Value;
use zaino_protocol::{SessionEventKind, SessionProgress, SessionStep, StepEntry, StepStatus};

pub(super) fn reduce(progress: &mut Option<SessionProgress>, event: &SessionEventKind) -> bool {
    match event {
        SessionEventKind::AgentUpdate { update } => {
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
        // A completed turn keeps its last Step; a cancelled turn falls back to Idle.
        SessionEventKind::TurnCompleted { stop_reason } if is_cancelled(stop_reason) => progress
            .as_mut()
            .is_some_and(|progress| progress.step.take().is_some()),
        _ => false,
    }
}

fn is_cancelled(stop_reason: &str) -> bool {
    stop_reason.eq_ignore_ascii_case("cancelled") || stop_reason.eq_ignore_ascii_case("canceled")
}

/// Resolve a start signal using the registered Workspace repository for bare numbers.
pub(super) fn ticket_binding(
    text: &str,
    repository: Option<&str>,
    source: zaino_protocol::BindingSource,
) -> Option<zaino_protocol::TicketBinding> {
    let branch_segment = text.rsplit('/').next()?;
    let branch_number = branch_segment
        .strip_prefix('#')
        .unwrap_or(branch_segment)
        .split_once('-')
        .and_then(|(n, _)| issue_number(n));
    let (repo, number) = if source == zaino_protocol::BindingSource::Branch
        && let Some(number) = branch_number
    {
        (None, number)
    } else {
        let text =
            if source == zaino_protocol::BindingSource::Branch && branch_segment.starts_with('#') {
                branch_segment
            } else {
                text
            };
        text.split(|c: char| c.is_whitespace() || "()[]{},;\"'`<>".contains(c))
            .find_map(|token| reference(token.trim_end_matches(['.', '!', '?', ':'])))?
    };
    Some(zaino_protocol::TicketBinding {
        repo: repo.or(repository)?.to_owned(),
        number,
        source,
    })
}

pub(super) fn issue_target(token: &str) -> Option<(Option<&str>, u64)> {
    if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
        return Some((None, issue_number(token)?));
    }
    reference(token)
}

pub(super) fn apply_gh_write(
    progress: &mut Option<SessionProgress>,
    write: &crate::session::gh_write::GhWrite,
) -> bool {
    let Some(source) = write.source else {
        return false;
    };
    let Some(repo) = write.repo.as_deref() else {
        return false;
    };
    let progress = progress.get_or_insert_with(SessionProgress::default);
    if progress.pinned {
        return false;
    }
    let binding = zaino_protocol::TicketBinding {
        repo: repo.to_owned(),
        number: write.number,
        source,
    };
    if progress.binding.as_ref() == Some(&binding) {
        return false;
    }
    if progress
        .binding
        .as_ref()
        .is_none_or(|old| old.repo != binding.repo || old.number != binding.number)
    {
        progress.github = zaino_protocol::TicketSnapshot::default();
    }
    progress.binding = Some(binding);
    true
}

fn issue_number(value: &str) -> Option<u64> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|n| *n > 0)
}

fn reference(token: &str) -> Option<(Option<&str>, u64)> {
    let (repo, number) = if let Some(url) = token
        .strip_prefix("https://")
        .or_else(|| token.strip_prefix("http://"))
    {
        let (host, path) = url.split_once('/')?;
        if !crate::workspace::is_github_host(&host.to_ascii_lowercase()) {
            return None;
        }
        let path = path.split(['?', '#']).next()?.trim_end_matches('/');
        path.split_once("/issues/")?
    } else {
        let (repo, number) = token.split_once('#')?;
        if repo.is_empty() {
            return Some((None, issue_number(number)?));
        }
        (repo, number)
    };
    let (owner, name) = repo.split_once('/')?;
    if ![owner, name]
        .into_iter()
        .all(crate::workspace::is_github_component)
    {
        return None;
    }
    Some((Some(repo), issue_number(number)?))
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
    fn ticket_reference_forms_and_boundaries() {
        use zaino_protocol::BindingSource::{Branch, FirstPrompt};
        assert!(ticket_binding("#2 then other/repo#3", None, FirstPrompt).is_none());
        for (text, source, expected) in [
            ("fix/213-x", Branch, Some(("a/b", 213))),
            ("fix/213-x/sub", Branch, None),
            ("fix/#42", Branch, Some(("a/b", 42))),
            ("213-x", FirstPrompt, None),
            ("(#42), then #43", FirstPrompt, Some(("a/b", 42))),
            ("other/project#7", FirstPrompt, Some(("other/project", 7))),
            (
                "https://github.com/x/y/issues/8.",
                FirstPrompt,
                Some(("x/y", 8)),
            ),
            ("https://example.org/x/y/issues/8", FirstPrompt, None),
            ("#0 #3oops", FirstPrompt, None),
        ] {
            let binding = ticket_binding(text, Some("a/b"), source);
            assert_eq!(
                binding.as_ref().map(|b| (b.repo.as_str(), b.number)),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn gh_writes_replace_binding_unless_pinned_or_uncounted() {
        let write = |repo: Option<&str>, number, source| crate::session::gh_write::GhWrite {
            repo: repo.map(str::to_owned),
            number,
            source,
        };
        let mut progress = None;
        assert!(!apply_gh_write(
            &mut progress,
            &write(None, 42, Some(zaino_protocol::BindingSource::GhComment))
        ));
        assert!(progress.is_none());
        assert!(apply_gh_write(
            &mut progress,
            &write(
                Some("a/b"),
                42,
                Some(zaino_protocol::BindingSource::GhComment)
            )
        ));
        assert_eq!(
            progress.as_ref().and_then(|p| p.binding.as_ref()).map(|b| (
                b.repo.as_str(),
                b.number,
                b.source
            )),
            Some(("a/b", 42, zaino_protocol::BindingSource::GhComment))
        );
        assert!(!apply_gh_write(
            &mut progress,
            &write(
                Some("a/b"),
                42,
                Some(zaino_protocol::BindingSource::GhComment)
            )
        ));
        assert!(apply_gh_write(
            &mut progress,
            &write(
                Some("a/b"),
                42,
                Some(zaino_protocol::BindingSource::GhClose)
            )
        ));
        assert!(!apply_gh_write(
            &mut progress,
            &write(Some("a/b"), 43, None)
        ));
        if let Some(progress) = &mut progress {
            progress.pinned = true;
        }
        assert!(!apply_gh_write(
            &mut progress,
            &write(
                Some("a/b"),
                44,
                Some(zaino_protocol::BindingSource::GhClaim)
            )
        ));
        assert_eq!(
            progress.as_ref().and_then(|p| p.binding.as_ref()).map(|b| (
                b.repo.as_str(),
                b.number,
                b.source
            )),
            Some(("a/b", 42, zaino_protocol::BindingSource::GhClose))
        );
    }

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
