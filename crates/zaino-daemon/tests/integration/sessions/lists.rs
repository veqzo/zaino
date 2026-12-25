//! `lists.changed`: what a current Client learns and an older one does not get.

use super::*;

const LISTS_CHANGED: &str = "lists.changed";

/// A current Client: it asks again only after an announcement.
struct Watcher {
    ws: WsClient,
    next_id: i64,
}

impl Watcher {
    async fn connect(harness: &SessionTestHarness) -> anyhow::Result<Self> {
        let mut ws = harness.connect().await?;
        let init = send_rpc(
            &mut ws,
            1,
            METHOD_INITIALIZE,
            Some(json!({
                "protocol_version": PROTOCOL_VERSION,
                "nonce": ([42_u8; 32]),
                "client_name": "zaino-lists-test",
                "client_version": "0.1.0",
                "capabilities": {
                    "live_notifications": true,
                    "session_progress": true,
                    "list_notifications": true
                }
            })),
        )
        .await?;
        assert_eq!(init["result"]["capabilities"]["list_notifications"], true);
        Ok(Self { ws, next_id: 2 })
    }

    /// Returns the next frame, or `None` after `wait` without one.
    async fn frame(&mut self, wait: Duration) -> anyhow::Result<Option<Value>> {
        loop {
            let Ok(message) = tokio::time::timeout(wait, self.ws.next()).await else {
                return Ok(None);
            };
            if let Message::Text(text) = message.context("ws stream closed")?? {
                return Ok(Some(serde_json::from_str(&text)?));
            }
        }
    }

    /// Sends one request. Also says whether an announcement came before the reply.
    async fn call(&mut self, method: &str, params: Value) -> anyhow::Result<(Value, bool)> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params});
        self.ws
            .send(Message::Text(request.to_string().into()))
            .await?;
        let mut announced = false;
        loop {
            let frame = self
                .frame(Duration::from_secs(20))
                .await?
                .context("no reply")?;
            announced |= frame["method"] == LISTS_CHANGED;
            if frame["id"] == id {
                assert!(frame["error"].is_null(), "{method} failed: {frame}");
                return Ok((frame["result"].clone(), announced));
            }
        }
    }

    /// Reads a list after each announcement until it shows what the test expects.
    async fn until(
        &mut self,
        mut announced: bool,
        method: &str,
        expected: impl Fn(&Value) -> bool,
    ) -> anyhow::Result<()> {
        loop {
            while !announced {
                let frame = self
                    .frame(Duration::from_secs(20))
                    .await?
                    .with_context(|| format!("no announcement for {method}"))?;
                announced = frame["method"] == LISTS_CHANGED;
            }
            let (list, again) = self.call(method, json!({})).await?;
            if expected(&list) {
                return Ok(());
            }
            announced = again;
        }
    }

    /// Reads until the Daemon is silent. Returns the number of announcements.
    async fn settle(&mut self) -> anyhow::Result<usize> {
        let mut count = 0;
        while let Some(frame) = self.frame(Duration::from_millis(500)).await? {
            count += usize::from(frame["method"] == LISTS_CHANGED);
        }
        Ok(count)
    }
}

#[tokio::test]
async fn a_current_client_hears_of_each_list_change_and_an_older_one_does_not() -> anyhow::Result<()>
{
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "slow_reply", None, Vec::new());
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let mut older = harness.connect().await?;
    initialize_v3(&mut older, 1).await?;
    let mut client = Watcher::connect(&harness).await?;

    let (added, announced) = client
        .call(METHOD_WORKSPACE_ADD, json!({"path": repo}))
        .await?;
    let workspace_id = added["workspace"]["id"].clone();
    client
        .until(announced, METHOD_WORKSPACE_LIST, |list| {
            list["workspaces"][0]["branch"] == "main"
        })
        .await?;

    let (created, announced) = client
        .call(
            METHOD_SESSION_CREATE,
            json!({"workspace_id": workspace_id, "harness": "fake"}),
        )
        .await?;
    let session_id = created["session"]["id"].clone();
    client
        .until(announced, METHOD_SESSION_LIST, |list| {
            list["sessions"][0]["id"] == session_id
        })
        .await?;
    client.settle().await?;
    assert_eq!(client.settle().await?, 0, "nothing changes");

    // A branch switch outside the Daemon.
    let switched = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["checkout", "-b", "elsewhere"])
        .output()?;
    assert!(switched.status.success());
    client
        .until(false, METHOD_WORKSPACE_LIST, |list| {
            list["workspaces"][0]["branch"] == "elsewhere"
        })
        .await?;

    let (_, announced) = client
        .call(
            METHOD_SESSION_PROMPT,
            json!({"session_id": session_id, "text": "hello"}),
        )
        .await?;
    client
        .until(announced, METHOD_SESSION_LIST, |list| {
            list["sessions"][0]["state"] == "idle"
        })
        .await?;

    let (_, announced) = client
        .call(METHOD_SESSION_ARCHIVE, json!({"session_id": session_id}))
        .await?;
    client
        .until(announced, METHOD_SESSION_LIST, |list| {
            list["sessions"].as_array().is_some_and(Vec::is_empty)
        })
        .await?;

    // The older Client asked for nothing new. Its requests work as before.
    older
        .send(Message::Text(
            json!({"jsonrpc":"2.0", "id":2, "method":METHOD_WORKSPACE_LIST, "params":{}})
                .to_string()
                .into(),
        ))
        .await?;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(20), older.next())
            .await?
            .context("ws stream closed")??;
        let Message::Text(text) = message else {
            continue;
        };
        let frame: Value = serde_json::from_str(&text)?;
        assert_ne!(frame["method"], LISTS_CHANGED);
        if frame["id"] == 2 {
            assert_eq!(frame["result"]["workspaces"][0]["branch"], "elsewhere");
            break;
        }
    }

    harness.handle.shutdown().await;
    Ok(())
}
