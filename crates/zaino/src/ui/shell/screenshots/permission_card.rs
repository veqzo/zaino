//! Screenshots for #439: open permission card, long queue, work lines, and bottom-centre island.

use anyhow::Context as _;
use zaino_protocol::{
    HarnessKind, PermissionDecision, PermissionOptionDto, SessionCreateParams,
    SessionEventEnvelope, SessionEventKind, SessionStateKind,
};

use super::{NavRoute, Setup, ZainoShell};
use crate::daemon_client::{DaemonClient as _, MockDaemonClient};

pub(super) struct PermissionDemoSessions {
    pub(super) open: String,
    pub(super) queue: String,
    pub(super) work: String,
}

fn allow_deny_options() -> Vec<PermissionOptionDto> {
    vec![
        PermissionOptionDto {
            option_id: "once".into(),
            name: "Allow once".into(),
            kind: "allow_once".into(),
        },
        PermissionOptionDto {
            option_id: "reject".into(),
            name: "Deny".into(),
            kind: "reject_once".into(),
        },
    ]
}

fn record(client: &MockDaemonClient, session_id: &str, seq: u64, event: SessionEventKind) {
    client.record_session_event(SessionEventEnvelope {
        session_id: session_id.to_owned(),
        seq,
        timestamp_ms: seq * 1_000,
        event,
    });
}

pub(super) async fn populate(client: &MockDaemonClient) -> anyhow::Result<PermissionDemoSessions> {
    let now = crate::model::progress::now_epoch_ms();
    let workspace_id = client
        .workspace_list()
        .await?
        .workspaces
        .first()
        .context("demo workspace missing")?
        .id
        .clone();

    let create = |title: &str| {
        let workspace_id = workspace_id.clone();
        let title = title.to_owned();
        async move {
            anyhow::Ok(
                client
                    .session_create(SessionCreateParams {
                        workspace_id,
                        title: Some(title),
                        harness: HarnessKind::DEFAULT.as_str().to_owned(),
                        role: Some("implementer".into()),
                        model: None,
                    })
                    .await?
                    .session
                    .id,
            )
        }
    };

    let open = create("Fix focus ring").await?;
    client.set_session_updated_at_ms(&open, now.saturating_sub(3 * 60 * 1000));
    record_open_permission(client, &open);
    client.set_session_state(&open, SessionStateKind::NeedsYou);

    let queue = create("Refactor parser").await?;
    client.set_session_updated_at_ms(&queue, now.saturating_sub(7 * 60 * 1000));
    record_queue_permissions(client, &queue);
    client.set_session_state(&queue, SessionStateKind::NeedsYou);

    let work = create("Permission outcomes").await?;
    client.set_session_updated_at_ms(&work, now.saturating_sub(14 * 60 * 1000));
    record_work_outcomes(client, &work);
    client.set_session_state(&work, SessionStateKind::Idle);

    Ok(PermissionDemoSessions { open, queue, work })
}

fn record_open_permission(client: &MockDaemonClient, session_id: &str) {
    record(
        client,
        session_id,
        1,
        SessionEventKind::PromptSubmitted {
            text: "Closing the active tab drops focus. Fix it and run the test.".into(),
            prompt_id: None,
        },
    );
    record(
        client,
        session_id,
        2,
        SessionEventKind::AgentMessageChunk {
            text: "Found it. `close_tab` updates `active_ix` without moving focus. I patched it and want to run the test now.".into(),
        },
    );
    record(
        client,
        session_id,
        3,
        SessionEventKind::PermissionRequested {
            request_id: "perm-open-1".into(),
            tool_call_id: Some("t-open-1".into()),
            title: "cargo test -p zaino tab_bar_test".into(),
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
}

fn record_queue_permissions(client: &MockDaemonClient, session_id: &str) {
    record(
        client,
        session_id,
        1,
        SessionEventKind::PromptSubmitted {
            text: "Clean up the parser and verify all cases.".into(),
            prompt_id: None,
        },
    );
    let long_cmd = (1..=18)
        .map(|i| format!("cargo test -p zaino --test parser case_{i:02} -- --nocapture"))
        .collect::<Vec<_>>()
        .join("\n");
    record(
        client,
        session_id,
        2,
        SessionEventKind::PermissionRequested {
            request_id: "perm-q-1".into(),
            tool_call_id: None,
            title: long_cmd,
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
    record(
        client,
        session_id,
        3,
        SessionEventKind::PermissionRequested {
            request_id: "perm-q-2".into(),
            tool_call_id: None,
            title: "cargo clippy --all-targets".into(),
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
}

fn record_work_outcomes(client: &MockDaemonClient, session_id: &str) {
    record(
        client,
        session_id,
        1,
        SessionEventKind::PromptSubmitted {
            text: "Verify permission work lines for all outcomes.".into(),
            prompt_id: None,
        },
    );
    record(
        client,
        session_id,
        2,
        SessionEventKind::PermissionRequested {
            request_id: "perm-ok".into(),
            tool_call_id: Some("t-ok".into()),
            title: "cargo test".into(),
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
    record(
        client,
        session_id,
        3,
        SessionEventKind::PermissionResolved {
            request_id: "perm-ok".into(),
            decision: PermissionDecision::Allow,
        },
    );
    record(
        client,
        session_id,
        4,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "t-ok", "kind": "execute",
                "title": "cargo test", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "1 passed"}}],
            }),
        },
    );
    record(
        client,
        session_id,
        5,
        SessionEventKind::PermissionRequested {
            request_id: "perm-deny".into(),
            tool_call_id: None,
            title: "rm -rf target".into(),
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
    record(
        client,
        session_id,
        6,
        SessionEventKind::PermissionResolved {
            request_id: "perm-deny".into(),
            decision: PermissionDecision::Deny,
        },
    );
    record(
        client,
        session_id,
        7,
        SessionEventKind::PermissionRequested {
            request_id: "perm-fail".into(),
            tool_call_id: Some("t-fail".into()),
            title: "cargo check --locked".into(),
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
    record(
        client,
        session_id,
        8,
        SessionEventKind::PermissionResolved {
            request_id: "perm-fail".into(),
            decision: PermissionDecision::Allow,
        },
    );
    record(
        client,
        session_id,
        9,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "t-fail", "kind": "execute",
                "title": "cargo check --locked", "status": "failed",
                "content": [{"type": "content", "content": {"type": "text", "text": "exit 101"}}],
            }),
        },
    );
    record(
        client,
        session_id,
        10,
        SessionEventKind::PermissionRequested {
            request_id: "perm-exp".into(),
            tool_call_id: None,
            title: "cargo fmt --check".into(),
            policy_files: vec!["standard-dev.toml".into()],
            options: allow_deny_options(),
        },
    );
    record(
        client,
        session_id,
        11,
        SessionEventKind::TurnCompleted {
            stop_reason: "cancelled".into(),
        },
    );
}

pub(super) fn capture(
    shot: &mut impl FnMut(&str, &Setup<'_>) -> anyhow::Result<()>,
    demo: &PermissionDemoSessions,
) -> anyhow::Result<()> {
    shot("439-permission-open", &|s: &mut ZainoShell, _, cx| {
        s.toast_view
            .update(cx, super::super::toast::ToastView::clear);
        s.change_workspace_tabs(cx, |m| m.open_session(&demo.open, false));
    })?;
    shot("439-permission-long-queue", &|s: &mut ZainoShell, _, cx| {
        s.toast_view
            .update(cx, super::super::toast::ToastView::clear);
        s.change_workspace_tabs(cx, |m| m.open_session(&demo.queue, false));
    })?;
    shot("439-permission-work-lines", &|s: &mut ZainoShell, _, cx| {
        s.toast_view
            .update(cx, super::super::toast::ToastView::clear);
        s.change_workspace_tabs(cx, |m| m.open_session(&demo.work, false));
    })?;
    shot("439-island-above-composer", &|s: &mut ZainoShell, _, cx| {
        s.toast_view
            .update(cx, super::super::toast::ToastView::clear);
        s.change_workspace_tabs(cx, |m| m.open_session(&demo.work, false));
    })?;
    shot("439-island-no-composer", &|s: &mut ZainoShell, _, cx| {
        s.toast_view
            .update(cx, super::super::toast::ToastView::clear);
        s.state.navigate(NavRoute::Lineups);
    })?;
    Ok(())
}
