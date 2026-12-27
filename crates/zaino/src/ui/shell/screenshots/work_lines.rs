//! Demo session fixtures for the #438 work-line screenshots.

use anyhow::Context as _;
use zaino_protocol::{HarnessKind, SessionCreateParams, SessionEventEnvelope, SessionEventKind};

use crate::daemon_client::{DaemonClient as _, MockDaemonClient};

pub(super) async fn populate_work_lines(
    client: &MockDaemonClient,
) -> anyhow::Result<(String, String)> {
    let now = crate::model::progress::now_epoch_ms();
    let workspaces = client.workspace_list().await?.workspaces;
    let workspace_id = workspaces
        .first()
        .context("demo workspace missing")?
        .id
        .clone();
    let closed = client
        .session_create(SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: Some("Work lines demo".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: Some("implementer".into()),
            model: None,
        })
        .await?
        .session
        .id;
    client.set_session_updated_at_ms(&closed, now.saturating_sub(6 * 60 * 1000));
    let record = |id: &str, seq: u64, ts: u64, event: SessionEventKind| {
        client.record_session_event(SessionEventEnvelope {
            session_id: id.to_owned(),
            seq,
            timestamp_ms: ts,
            event,
        });
    };
    for (seq, ts, event) in work_lines_demo_events() {
        record(&closed, seq, ts, event);
    }

    let folded = client
        .session_create(SessionCreateParams {
            workspace_id,
            title: Some("Folded user message".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: Some("implementer".into()),
            model: None,
        })
        .await?
        .session
        .id;
    client.set_session_updated_at_ms(&folded, now.saturating_sub(11 * 60 * 1000));
    let long_prompt = (1..=26)
        .map(|i| format!("Line {i}: checking the timeline work line layout and wrapping."))
        .collect::<Vec<_>>()
        .join("\n");
    record(
        &folded,
        1,
        100,
        SessionEventKind::PromptSubmitted {
            text: long_prompt,
            prompt_id: None,
        },
    );
    record(
        &folded,
        2,
        200,
        SessionEventKind::AgentMessageChunk {
            text:
                "Got it — I see all 26 lines of your specification and will apply the changes now."
                    .into(),
        },
    );
    Ok((closed, folded))
}

fn work_lines_demo_events() -> Vec<(u64, u64, SessionEventKind)> {
    vec![
        (
            1,
            100,
            SessionEventKind::PromptSubmitted {
                text: "Closing the active tab with Ctrl+W drops focus to the root window. Fix it and add a test.".into(),
                prompt_id: None,
            },
        ),
        (
            2,
            200,
            SessionEventKind::AgentMessageChunk {
                text: "Found it. close_tab changes the active tab without moving focus. I am fixing that now.".into(),
            },
        ),
        (
            3,
            300,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "cmd-1", "kind": "execute",
                    "title": "cargo test -p zaino-ui", "status": "completed",
                    "rawInput": {"command": "cargo test -p zaino-ui"},
                    "rawOutput": "running 4 tests\ntest tab_bar::keeps_focus ... ok\ntest tab_bar::closes_left ... ok\ntest tab_bar::switches_set ... ok\ntest result: ok. 4 passed; 0 failed",
                }),
            },
        ),
        (
            4,
            1500,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "cmd-2", "kind": "execute",
                    "title": "rg close_tab crates/", "status": "completed",
                    "rawInput": {"command": "rg close_tab crates/"},
                    "rawOutput": "crates/zaino-ui/src/tab_bar.rs:42",
                }),
            },
        ),
        (
            5,
            2100,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "cmd-3", "kind": "execute",
                    "title": "cargo clippy --all-targets", "status": "failed",
                    "rawInput": {"command": "cargo clippy --all-targets"},
                    "rawOutput": "error: unused variable `ix`\nexit 101",
                }),
            },
        ),
        (
            6,
            2500,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "edit-1", "kind": "edit",
                    "title": "Edit tab_bar.rs", "status": "completed",
                    "content": [{
                        "type": "diff", "path": "crates/zaino-ui/src/tab_bar.rs",
                        "oldText": "pub fn close_tab(&mut self, ix: usize) {\n    self.tabs.remove(ix);\n    self.active_ix = ix.min(self.tabs.len());\n    cx.notify();\n}\n",
                        "newText": "pub fn close_tab(&mut self, ix: usize) {\n    let was_active = ix == self.active_ix;\n    self.tabs.remove(ix);\n    self.active_ix = self.next_active(ix);\n    if was_active {\n        self.focus_tab(self.active_ix, window, cx);\n    }\n    cx.notify();\n}\n",
                    }],
                }),
            },
        ),
        (
            7,
            3000,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "sub-1", "kind": "subagent",
                    "title": "Check callers", "status": "in_progress",
                }),
            },
        ),
        (
            8,
            3200,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": "sub-2", "kind": "subagent",
                    "title": "Review focus handling", "status": "completed",
                }),
            },
        ),
    ]
}
