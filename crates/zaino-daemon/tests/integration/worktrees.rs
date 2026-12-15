use super::*;

#[cfg(unix)]
#[tokio::test]
async fn setup_streams_and_check_can_be_cancelled() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(
        repo.join("zaino.toml"),
        r#"
[scripts]
setup = "echo setup-ran; echo setup-warning >&2; exit 7"
check = "echo check-started; sleep 60; touch too-late"
"#,
    )?;
    git(&repo, &["add", "zaino.toml"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "scripts",
        ],
    )?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let created = send_rpc(
        &mut ws,
        3,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "branch": "with-scripts", "new_branch": true,
        })),
    )
    .await?;
    let changed = notification(&mut ws, "workspace.changed").await?;
    let workspace = &changed["workspace"];
    let mut stdout = String::new();
    let mut stderr = String::new();
    loop {
        let event = notification(&mut ws, "script.output").await?;
        assert_eq!(event["operation_id"], created["result"]["operation_id"]);
        assert_eq!(event["script"], "setup");
        match event["kind"].as_str() {
            Some("stdout") => stdout.push_str(event["text"].as_str().context("stdout text")?),
            Some("stderr") => stderr.push_str(event["text"].as_str().context("stderr text")?),
            Some("finished") => {
                assert_eq!(event["exit_code"], 7);
                break;
            }
            _ => anyhow::bail!("unexpected script event: {event}"),
        }
    }
    assert_eq!(stdout, "setup-ran\n");
    assert_eq!(stderr, "setup-warning\n");
    let check = send_rpc(
        &mut ws,
        4,
        "workspace.run_script",
        Some(json!({
            "workspace_id": workspace["id"],
        })),
    )
    .await?;
    assert!(check["error"].is_null(), "{check}");
    let started = notification(&mut ws, "script.output").await?;
    assert_eq!(started["text"], "check-started\n");
    // Archive waits for the running check. Disconnect before it acquires the lock.
    let mut archiver = harness.connect().await?;
    initialize_v3(&mut archiver, 1).await?;
    let archive_request = json!({
        "jsonrpc": "2.0", "id": 2, "method": "workspace.archive",
        "params": {"workspace_id": workspace["id"], "force": true},
    });
    archiver
        .send(Message::Text(archive_request.to_string().into()))
        .await?;
    archiver.send(Message::Ping(vec![1].into())).await?;
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), archiver.next())
            .await?
            .context("archive socket closed before pong")??;
        if matches!(frame, Message::Pong(bytes) if bytes.as_ref() == [1]) {
            break;
        }
    }
    archiver.close(None).await?;
    let closed = tokio::time::timeout(Duration::from_secs(5), archiver.next()).await?;
    assert!(
        matches!(closed, Some(Ok(Message::Close(_))) | None),
        "{closed:?}"
    );
    let cancelled = send_rpc(
        &mut ws,
        5,
        "workspace.cancel_operation",
        Some(check["result"].clone()),
    )
    .await?;
    assert!(cancelled["error"].is_null(), "{cancelled}");
    let finished = notification(&mut ws, "script.output").await?;
    assert_eq!(finished["kind"], "finished");
    assert_eq!(finished["error"], "Workspace script cancelled");
    let path = Path::new(workspace["path"].as_str().context("worktree path")?);
    assert!(path.join("zaino.toml").is_file());
    assert!(!path.join("too-late").exists());
    let listed = send_rpc(&mut ws, 6, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(listed["result"]["workspaces"][1], *workspace);
    harness.handle.shutdown().await;
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

async fn notification(ws: &mut WsClient, method: &str) -> anyhow::Result<Value> {
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(frame) = ws.next().await {
            if let Message::Text(text) = frame? {
                let value: Value = serde_json::from_str(&text)?;
                if value["method"] == method {
                    return Ok(value["params"].clone());
                }
            }
        }
        anyhow::bail!("socket closed before {method}")
    })
    .await?
}

#[tokio::test]
async fn creates_and_lists_a_branch_from_a_clone() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "slow_reply", None, vec![]);
    let root = harness.tmp.path();
    let seed = root.join("seed");
    init_git_repo(&seed)?;
    git(
        &seed,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    )?;
    git(root, &["clone", "--bare", "seed", "remote.git"])?;
    git(root, &["clone", "remote.git", "source"])?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": root.join("source")})),
    )
    .await?;
    let response = send_rpc(
        &mut ws,
        3,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "branch": "feature/one",
            "new_branch": true,
        })),
    )
    .await?;
    assert!(response["error"].is_null(), "{response}");
    let changed = notification(&mut ws, "workspace.changed").await?;
    assert_eq!(changed["operation_id"], response["result"]["operation_id"]);
    let workspace = &changed["workspace"];
    assert_eq!(workspace["branch"], "feature/one");
    let path = Path::new(workspace["path"].as_str().context("worktree path")?);
    assert!(path.starts_with(root.join("data/workspaces")));
    assert!(path.join(".git").is_file());
    let listed = send_rpc(&mut ws, 4, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(listed["result"]["workspaces"][1], *workspace);
    let session = send_rpc(
        &mut ws,
        40,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace["id"], "harness": "fake", "title": "Worktree Session",
        })),
    )
    .await?;
    assert!(session["error"].is_null(), "{session}");
    let session_id = &session["result"]["session"]["id"];
    std::fs::write(path.join("pending"), "preserve this edit")?;
    let refused = send_rpc(
        &mut ws,
        5,
        "workspace.archive",
        Some(json!({
            "workspace_id": workspace["id"],
        })),
    )
    .await?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("confirmation required"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("pending"))?,
        "preserve this edit"
    );
    let session = send_rpc(
        &mut ws,
        41,
        "session.get",
        Some(json!({"session_id": session_id})),
    )
    .await?;
    assert_eq!(session["result"]["session"]["archived"], false);
    let archived = send_rpc(
        &mut ws,
        6,
        "workspace.archive",
        Some(json!({
            "workspace_id": workspace["id"], "force": true,
        })),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    assert!(!path.exists());
    let session = send_rpc(
        &mut ws,
        42,
        "session.get",
        Some(json!({"session_id": session_id})),
    )
    .await?;
    assert_eq!(session["result"]["session"]["archived"], true);
    git(
        &root.join("source"),
        &["show-ref", "--verify", "refs/heads/feature/one"],
    )?;
    let existing = send_rpc(
        &mut ws,
        7,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "branch": "feature/one",
        })),
    )
    .await?;
    let changed = notification(&mut ws, "workspace.changed").await?;
    assert_eq!(changed["operation_id"], existing["result"]["operation_id"]);
    assert_eq!(changed["workspace"]["branch"], "feature/one", "{changed}");
    let existing_path = Path::new(
        changed["workspace"]["path"]
            .as_str()
            .context("worktree path")?,
    );
    let existing_path_text = existing_path.to_str().context("UTF-8 worktree path")?;
    git(
        &root.join("source"),
        &["worktree", "lock", existing_path_text],
    )?;
    let refused = send_rpc(
        &mut ws,
        8,
        "workspace.archive",
        Some(json!({
            "workspace_id": changed["workspace_id"], "force": true,
        })),
    )
    .await?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("locked"),
        "{refused}"
    );
    assert!(existing_path.join(".git").is_file());
    let listed = send_rpc(&mut ws, 9, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(listed["result"]["workspaces"][1], changed["workspace"]);
    harness.handle.shutdown().await;
    Ok(())
}
