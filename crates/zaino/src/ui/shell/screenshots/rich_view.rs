use crate::daemon_client::{DaemonClient, MockDaemonClient};
use zaino_protocol::{
    HarnessKind, SessionCreateParams, SessionEventEnvelope, SessionEventKind, SessionStateKind,
    WorkspaceAddParams,
};

pub(super) async fn populate(client: &MockDaemonClient, mode: &str) -> anyhow::Result<String> {
    let now = crate::model::progress::now_epoch_ms();
    let ws = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/zaino".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let session_id = client
        .session_create(SessionCreateParams {
            workspace_id: ws.id,
            title: Some("Test results".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await?
        .session
        .id;
    client.set_session_updated_at_ms(&session_id, now.saturating_sub(60 * 1000));

    let mut view = serde_json::json!({"version":1,"title":"Test run","widgets":[
{"type":"metric","label":"tests passed","value":"1,284"},
{"type":"metric","label":"failed","value":"0"},
{"type":"metric","label":"total time","value":"2m 49s"},
{"type":"table","columns":["Crate","Time"],"rows":[["zaino","94s"],["zaino-daemon","46s"],["zaino-harness","18s"]]},
{"type":"callout","text":"All tests passed.","state":"success"},
{"type":"file_link","path":"crates/zaino/src/main.rs"}]});
    if mode == "graph" {
        view = serde_json::json!({"version":1,"title":"Path of a prompt","widgets":[{"type":"graph","nodes":[
 {"id":"client","title":"Client","detail":"zaino"},
 {"id":"daemon","title":"Daemon","detail":"owns Sessions","path":"crates/zaino-daemon/src/session.rs:1240"},
 {"id":"harness","title":"Harness","detail":HarnessKind::DEFAULT.display_name()},
 {"id":"store","title":"Store","detail":"~/.zaino"}],
 "edges":[{"from":"client","to":"daemon"},{"from":"daemon","to":"harness"},{"from":"daemon","to":"store"}]}]});
    }
    if mode == "overflow" {
        view["widgets"][3]["rows"] = serde_json::json!(
            (1..=24)
                .map(|i| [format!("Suite {i}"), format!("{i}s")])
                .collect::<Vec<_>>()
        );
    }
    if mode == "unknown" {
        view["widgets"] = serde_json::json!([{"type":"future_widget"}]);
    }
    if mode == "scaled"
        && let Some(items) = view["widgets"].as_array_mut()
    {
        items.remove(3);
        items.truncate(4);
    }
    if mode != "overflow" {
        client.record_session_event(SessionEventEnvelope {
        session_id: session_id.clone(),
        seq: 1,
        timestamp_ms: now,
        event: SessionEventKind::AgentMessageChunk {
            text: if mode=="graph"{"This is the path of a prompt. The Daemon owns the Session, so the work continues when you close the app."}else{"All tests pass. Most of the time goes to the Client tests, so I would start there."}
                    .into(),
        },
    });
    }
    client.record_session_event(SessionEventEnvelope {
        session_id: session_id.clone(),
        seq: if mode == "overflow" { 1 } else { 2 },
        timestamp_ms: now,
        event: SessionEventKind::AgentView { view },
    });
    client.set_session_state(&session_id, SessionStateKind::Idle);
    Ok(session_id)
}
