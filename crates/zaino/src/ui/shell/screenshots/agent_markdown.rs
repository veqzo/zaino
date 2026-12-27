use super::{AgentConfigMode, Setup, SidebarItem, UiScale};
use crate::daemon_client::{DaemonClient, MockDaemonClient};
use zaino_protocol::{
    HarnessKind, SessionCreateParams, SessionEventEnvelope, SessionEventKind, SessionStateKind,
    WorkspaceAddParams,
};

/// Creates two demo sessions for #441 screenshots:
/// 1. A finished agent message showing every §17.1 Markdown element.
/// 2. A streaming agent message with a finished heading/paragraph and an open code block.
pub(super) async fn populate_agent_markdown(
    client: &MockDaemonClient,
) -> anyhow::Result<(String, String)> {
    let now = crate::model::progress::now_epoch_ms();
    let ws = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/zaino".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;

    let full = client
        .session_create(SessionCreateParams {
            workspace_id: ws.id.clone(),
            title: Some("Fix GPUI focus ring".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await?
        .session
        .id;
    client.set_session_updated_at_ms(&full, now.saturating_sub(8 * 60 * 1000));
    let full_md = concat!(
        "## Focus after closing a tab\n\n",
        "The bug is fixed. `close_tab` now moves the focus to the next tab. See [GPUI docs](https://gpui.rs) for details:\n\n",
        "- `next_active` finds the tab that gets the focus\n",
        "- A new test covers closing the last tab in `tab_bar.rs:142`\n\n",
        "```rust\n",
        "fn next_active(&self, closed: usize) -> usize {\n",
        "    closed.min(self.tabs.len().saturating_sub(1))\n",
        "}\n",
        "```\n\n",
        "## Results\n\n",
        "| Case | Before | After |\n",
        "| --- | --- | --- |\n",
        "| Close the active tab | Focus is lost | Next tab |\n",
        "| Close the last tab | Focus is lost | New session |\n\n",
        "> Other windows keep their focus. I did not change that.\n",
    );
    client.record_session_event(SessionEventEnvelope {
        session_id: full.clone(),
        seq: 1,
        timestamp_ms: 1_700_000_000_000,
        event: SessionEventKind::AgentMessageChunk {
            text: full_md.into(),
        },
    });
    client.set_session_state(&full, SessionStateKind::Idle);

    let streaming = client
        .session_create(SessionCreateParams {
            workspace_id: ws.id,
            title: Some("Streaming Markdown preview".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await?
        .session
        .id;
    client.set_session_updated_at_ms(&streaming, now.saturating_sub(2 * 60 * 1000));
    let stream_md = concat!(
        "## Refactoring tab focus\n\n",
        "I finished updating the selector helper. Now writing the patch:\n\n",
        "```rust\n",
        "pub fn focus_after_close(tabs: usize, closed: usize) -> Option<usize> {\n",
        "    if tabs == 0 {\n",
        "        return None;\n",
        "    }\n",
    );
    client.record_session_event(SessionEventEnvelope {
        session_id: streaming.clone(),
        seq: 1,
        timestamp_ms: 1_700_000_000_000,
        event: SessionEventKind::AgentMessageChunk {
            text: stream_md.into(),
        },
    });
    client.set_session_state(&streaming, SessionStateKind::Running);

    Ok((full, streaming))
}

pub(super) fn capture_agent_markdown_shots(
    md_full: &str,
    md_streaming: &str,
    shot: &mut impl FnMut(&str, &Setup<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    shot("441-agent-markdown", &|s, _, cx| {
        s.settings_page
            .update(cx, |page, cx| page.set_ui_scale(UiScale::Normal, cx));
        s.change_workspace_tabs(cx, |m| m.open_session(md_full, false));
    })?;
    shot("441-agent-streaming", &|s, _, cx| {
        s.change_workspace_tabs(cx, |m| m.open_session(md_streaming, false));
    })?;
    shot("441-skill-preview", &|s, w, cx| {
        s.activate_sidebar(SidebarItem::AgentConfig, w, cx);
        s.set_agent_config_mode(AgentConfigMode::Files, cx);
    })?;
    Ok(())
}
