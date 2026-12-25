//! A Harness that is slow to start, and the requests around it (#242).

use std::path::PathBuf;

use zaino_protocol::{
    METHOD_REQUEST_CANCEL, METHOD_WORKSPACE_ARCHIVE, METHOD_WORKSPACE_DIFF, METHOD_WORKSPACE_LIST,
};

use super::*;

/// Longer than any test waits, and longer than no ACP limit.
const HANGS_MS: u64 = 60_000;

struct SlowStart {
    harness: SessionTestHarness,
    ws: WsClient,
    workspace_id: String,
    pid_path: PathBuf,
}

impl SlowStart {
    /// `delay_ms` delays both `initialize` and `session/new`.
    async fn new(delay_ms: u64, extra: &[&str]) -> anyhow::Result<Self> {
        let harness = SessionTestHarness::start().await?;
        let repo = harness.tmp.path().join("repo");
        init_git_repo(&repo)?;
        let pid_path = harness.tmp.path().join("agent.pid");
        let mut args = vec![
            "--start-delay-ms".to_owned(),
            delay_ms.to_string(),
            "--pid-file".to_owned(),
            pid_path.display().to_string(),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        register_fake_harness(&harness.handle, "echo", None, args);
        let mut ws = harness.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let added = send_rpc(
            &mut ws,
            2,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": repo})),
        )
        .await?;
        let workspace_id = added["result"]["workspace"]["id"]
            .as_str()
            .with_context(|| format!("workspace add failed: {added}"))?
            .to_owned();
        Ok(Self {
            harness,
            ws,
            workspace_id,
            pid_path,
        })
    }

    async fn create(&mut self, id: i64) -> anyhow::Result<()> {
        let params = json!({"workspace_id": self.workspace_id, "harness": "fake"});
        send(&mut self.ws, Some(id), METHOD_SESSION_CREATE, params).await
    }

    async fn agent_pid(&self) -> anyhow::Result<u32> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(raw) = std::fs::read_to_string(&self.pid_path)
                && let Ok(pid) = raw.parse()
            {
                return Ok(pid);
            }
            anyhow::ensure!(tokio::time::Instant::now() < deadline, "no agent pid");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn session_dirs(&self) -> anyhow::Result<Vec<PathBuf>> {
        match std::fs::read_dir(self.harness.tmp.path().join("data/sessions")) {
            Ok(entries) => entries
                .map(|entry| Ok(entry?.path()))
                .collect::<anyhow::Result<_>>(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    /// No process, no `sess-N` directory and no Session is left.
    async fn assert_nothing_left(&self, pid: u32) -> anyhow::Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while process_exists(pid)? || !self.session_dirs()?.is_empty() {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "left after start: process {pid} alive: {}, directories: {:?}",
                process_exists(pid)?,
                self.session_dirs()?
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut ws = self.harness.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let list = send_rpc(
            &mut ws,
            2,
            METHOD_SESSION_LIST,
            Some(json!({"include_archived": true})),
        )
        .await?;
        assert_eq!(list["result"]["sessions"], json!([]), "{list}");
        Ok(())
    }
}

#[cfg(unix)]
fn process_exists(pid: u32) -> anyhow::Result<bool> {
    let pid = nix::unistd::Pid::from_raw(pid.try_into()?);
    Ok(nix::sys::signal::kill(pid, None) != Err(nix::errno::Errno::ESRCH))
}

#[cfg(windows)]
fn process_exists(pid: u32) -> anyhow::Result<bool> {
    super::windows_process_exists(pid)
}

async fn send(
    ws: &mut WsClient,
    id: Option<i64>,
    method: &str,
    params: Value,
) -> anyhow::Result<()> {
    let mut payload = json!({"jsonrpc": "2.0", "method": method, "params": params});
    if let Some(id) = id {
        payload["id"] = json!(id);
    }
    ws.send(Message::Text(payload.to_string().into())).await?;
    Ok(())
}

/// The next response in arrival order.
async fn next_response(ws: &mut WsClient) -> anyhow::Result<Value> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(30), ws.next())
            .await?
            .context("ws stream closed")??;
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text)?;
            if value.get("id").is_some() {
                return Ok(value);
            }
        }
    }
}

#[tokio::test]
async fn slow_start_gives_a_usable_session_and_does_not_block_other_requests() -> anyhow::Result<()>
{
    // The delay applies to initialize and to session/new. Processes start slowly on Windows.
    let step_ms = if cfg!(windows) { 4_000 } else { 1_000 };
    let mut test = SlowStart::new(step_ms, &[]).await?;
    let started = tokio::time::Instant::now();
    test.create(10).await?;
    test.agent_pid().await?;
    let workspace = json!({"workspace_id": test.workspace_id});
    send(&mut test.ws, Some(11), METHOD_WORKSPACE_DIFF, workspace).await?;
    send(&mut test.ws, Some(12), METHOD_SESSION_LIST, json!({})).await?;

    let mut answered = Vec::new();
    for _ in 0..2 {
        let response = next_response(&mut test.ws).await?;
        assert!(response["error"].is_null(), "{response}");
        answered.push(response["id"].as_i64().context("id")?);
    }
    answered.sort_unstable();
    assert_eq!(answered, [11, 12]);

    let created = next_response(&mut test.ws).await?;
    assert_eq!(created["id"], 10);
    assert!(created["error"].is_null(), "{created}");
    assert!(started.elapsed() > Duration::from_millis(step_ms * 3 / 2));
    let prompted = send_rpc(
        &mut test.ws,
        13,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": created["result"]["session"]["id"], "text": "hello"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    test.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_start_leaves_no_process_directory_or_session() -> anyhow::Result<()> {
    let mut test = SlowStart::new(HANGS_MS, &[]).await?;
    test.create(10).await?;
    let pid = test.agent_pid().await?;
    send(&mut test.ws, None, METHOD_REQUEST_CANCEL, json!({"id": 10})).await?;

    let response = next_response(&mut test.ws).await?;
    assert_eq!(response["id"], 10);
    assert_eq!(
        response["error"]["message"], "Session start cancelled",
        "{response}"
    );
    test.assert_nothing_left(pid).await?;
    test.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn disconnect_during_a_start_leaves_no_process_directory_or_session() -> anyhow::Result<()> {
    let mut test = SlowStart::new(HANGS_MS, &[]).await?;
    test.create(10).await?;
    let pid = test.agent_pid().await?;
    test.ws.close(None).await?;

    test.assert_nothing_left(pid).await?;
    test.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn failed_start_reports_the_error_and_leaves_nothing() -> anyhow::Result<()> {
    let mut test = SlowStart::new(100, &["--fail-start"]).await?;
    test.create(10).await?;
    let response = next_response(&mut test.ws).await?;
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("synthetic start failure")),
        "{response}"
    );
    let pid = test.agent_pid().await?;
    test.assert_nothing_left(pid).await?;
    test.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn short_launch_value_does_not_hide_an_acp_error() -> anyhow::Result<()> {
    let mut test = SlowStart::new(100, &[]).await?;
    let env = BTreeMap::from([("DEBUG".to_owned(), "a".to_owned())]);
    let adapter = FakeHarnessAdapter::new(env!("CARGO_BIN_EXE_fake-acp-agent"))
        .with_args(vec!["--fail-start".to_owned()])
        .with_env(env);
    test.harness.handle.register_test_harness(Arc::new(adapter));
    test.create(10).await?;
    let response = next_response(&mut test.ws).await?;
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("synthetic start failure")),
        "{response}"
    );
    test.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_queued_change_does_not_run_and_keeps_the_order() -> anyhow::Result<()> {
    let mut test = SlowStart::new(HANGS_MS, &[]).await?;
    let other = test.harness.tmp.path().join("other");
    init_git_repo(&other)?;
    test.create(10).await?;
    let pid = test.agent_pid().await?;
    // A waits for the start, B waits for A, C waits for both.
    let workspace = json!({"workspace_id": test.workspace_id});
    send(&mut test.ws, Some(11), METHOD_WORKSPACE_ARCHIVE, workspace).await?;
    let add = json!({"path": other});
    send(&mut test.ws, Some(12), METHOD_WORKSPACE_ADD, add).await?;
    send(&mut test.ws, None, METHOD_REQUEST_CANCEL, json!({"id": 12})).await?;
    send(&mut test.ws, Some(13), METHOD_WORKSPACE_LIST, json!({})).await?;
    let early = tokio::time::timeout(Duration::from_millis(500), next_response(&mut test.ws)).await;
    assert!(
        early.is_err(),
        "answered before the archive ended: {early:?}"
    );

    send(&mut test.ws, None, METHOD_REQUEST_CANCEL, json!({"id": 10})).await?;
    let mut responses = std::collections::BTreeMap::new();
    let mut order = Vec::new();
    for _ in 0..4 {
        let response = next_response(&mut test.ws).await?;
        let id = response["id"].as_i64().context("id")?;
        order.push(id);
        responses.insert(id, response);
    }
    let position = |wanted| order.iter().position(|id| *id == wanted);
    assert!(position(11) < position(13), "{order:?}");
    assert_eq!(
        responses[&12]["error"]["message"], "request cancelled",
        "{responses:?}"
    );
    // The main checkout cannot be archived. The archive still ran after the start.
    assert_eq!(
        responses[&11]["error"]["message"], "workspace is not a Daemon-managed worktree",
        "{responses:?}"
    );
    assert!(responses[&13]["error"].is_null(), "{responses:?}");
    let listed = responses[&13]["result"].to_string();
    assert!(!listed.contains("other"), "{listed}");
    test.assert_nothing_left(pid).await?;
    test.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn open_requests_of_one_client_stay_limited() -> anyhow::Result<()> {
    let mut test = SlowStart::new(HANGS_MS, &[]).await?;
    test.create(10).await?;
    let pid = test.agent_pid().await?;
    // The archive waits for the start, and each later add waits for the archive.
    let workspace = json!({"workspace_id": test.workspace_id});
    send(&mut test.ws, Some(11), METHOD_WORKSPACE_ARCHIVE, workspace).await?;
    for id in 12..76 {
        let params = json!({"path": "missing"});
        send(&mut test.ws, Some(id), METHOD_WORKSPACE_ADD, params).await?;
    }
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match test.ws.next().await {
                None | Some(Err(_) | Ok(Message::Close(_))) => break None,
                Some(Ok(Message::Text(frame))) if frame.contains("\"id\":") => break Some(frame),
                Some(Ok(_)) => {}
            }
        }
    })
    .await?;
    assert_eq!(closed, None, "the 66th open request must close the socket");
    test.assert_nothing_left(pid).await?;
    test.harness.handle.shutdown().await;
    Ok(())
}
