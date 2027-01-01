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
    let first = notification(&mut ws, "script.output").await?;
    assert_eq!(first["kind"], "started");
    assert_eq!(first["operation_id"], created["result"]["operation_id"]);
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
    assert_eq!(
        notification(&mut ws, "script.output").await?["kind"],
        "started"
    );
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

fn commit(repo: &Path) -> anyhow::Result<()> {
    git(repo, &["add", "-A"])?;
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    )
}

#[tokio::test]
async fn workspace_list_marks_managed_worktrees_and_archive_preserves_branch() -> anyhow::Result<()>
{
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
    let normal_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("normal workspace id")?;
    let created = send_rpc(
        &mut ws,
        3,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": normal_id,
            "branch": "feature/marked",
            "new_branch": true,
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let changed = notification(&mut ws, "workspace.changed").await?;
    assert_eq!(changed["workspace"]["managed_worktree"], true, "{changed}");
    let id = changed["workspace"]["id"]
        .as_str()
        .context("worktree id")?
        .to_owned();
    let listed = send_rpc(&mut ws, 4, METHOD_WORKSPACE_LIST, None).await?;
    let entries = listed["result"]["workspaces"]
        .as_array()
        .context("workspaces")?;
    let normal = entries
        .iter()
        .find(|entry| entry["id"] == normal_id)
        .context("normal workspace")?;
    assert!(
        !normal
            .as_object()
            .context("normal workspace object")?
            .contains_key("managed_worktree"),
        "{normal}"
    );
    let managed = entries
        .iter()
        .find(|entry| entry["id"] == id)
        .context("managed workspace")?;
    assert_eq!(managed["managed_worktree"], true, "{managed}");
    let archived = send_rpc(
        &mut ws,
        5,
        "workspace.archive",
        Some(json!({"workspace_id": id, "force": true})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    git(
        root.join("source").as_path(),
        &["show-ref", "--verify", "refs/heads/feature/marked"],
    )?;
    let listed = send_rpc(&mut ws, 6, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(
        listed["result"]["workspaces"]
            .as_array()
            .context("workspaces")?
            .len(),
        1
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn workspace_diff_uses_merge_base_and_includes_working_changes() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    for name in ["modified", "deleted", "before"] {
        std::fs::write(repo.join(name), format!("{name}\n"))?;
    }
    commit(&repo)?;
    git(&repo, &["branch", "feature"])?;
    std::fs::write(repo.join("upstream"), "unrelated")?;
    commit(&repo)?;
    git(&repo, &["checkout", "feature"])?;
    git(&repo, &["mv", "before", "after"])?;
    std::fs::write(repo.join("added"), "hello\n")?;
    commit(&repo)?;
    std::fs::remove_file(repo.join("deleted"))?;
    std::fs::write(repo.join("modified"), "edited\n")?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let id = &added["result"]["workspace"]["id"];
    let result = send_rpc(
        &mut ws,
        3,
        "workspace.diff",
        Some(json!({"workspace_id":id})),
    )
    .await?;
    for (path, expected) in [
        ("added", "+hello"),
        ("deleted", "-deleted"),
        ("modified", "-modified\n+edited"),
        ("after", "rename from before\nrename to after"),
    ] {
        let response = send_rpc(
            &mut ws,
            4,
            "workspace.file_diff",
            Some(json!({"workspace_id":id,"path":path})),
        )
        .await?;
        assert!(
            response["result"]["patch"]
                .as_str()
                .is_some_and(|patch| patch.contains(expected)),
            "{response}"
        );
    }
    for path in ["../other", ":(glob)*", "before"] {
        let response = send_rpc(
            &mut ws,
            5,
            "workspace.file_diff",
            Some(json!({"workspace_id":id,"path":path})),
        )
        .await?;
        assert_eq!(response["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    }
    let files = result["result"]
        .as_array()
        .with_context(|| result.to_string())?;
    assert_eq!(files.len(), 4);
    for (path, status, added, removed) in [
        ("added", "added", 1, 0),
        ("after", "renamed", 0, 0),
        ("deleted", "deleted", 0, 1),
        ("modified", "modified", 1, 1),
    ] {
        let file = files
            .iter()
            .find(|f| f["path"] == path)
            .context("missing file")?;
        assert_eq!(file["status"], status);
        assert_eq!(file["added"], added);
        assert_eq!(file["removed"], removed);
        if path == "after" {
            assert_eq!(file["old_path"], "before");
        }
    }
    Ok(())
}

#[tokio::test]
async fn workspace_diff_binary_reports_sizes() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(repo.join("bytes"), [0, 1, 2])?;
    commit(&repo)?;
    std::fs::write(repo.join("bytes"), [0, 3])?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let id = &added["result"]["workspace"]["id"];
    let result = send_rpc(
        &mut ws,
        3,
        "workspace.file_diff",
        Some(json!({"workspace_id":id,"path":"bytes"})),
    )
    .await?;
    assert_eq!(result["result"]["sizes"], json!([3, 2]), "{result}");
    assert!(result["result"]["file"]["added"].is_null());
    Ok(())
}

#[tokio::test]
async fn workspace_diff_untracked_respects_ignores_and_preserves_index() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(repo.join(".gitignore"), "ignored\n")?;
    commit(&repo)?;
    let index = std::fs::read(repo.join(".git/index"))?;
    std::fs::create_dir(repo.join("nested"))?;
    std::fs::write(repo.join("new.txt"), "one\ntwo")?;
    std::fs::write(repo.join("nested/file name"), "nested\n")?;
    std::fs::write(repo.join("bytes"), [0, 1, 2])?;
    std::fs::write(repo.join("ignored"), "hidden")?;
    #[cfg(unix)]
    {
        std::fs::write(harness.tmp.path().join("outside"), "private content")?;
        std::os::unix::fs::symlink("../outside", repo.join("link"))?;
    }
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let id = &added["result"]["workspace"]["id"];
    let result = send_rpc(
        &mut ws,
        3,
        "workspace.diff",
        Some(json!({"workspace_id":id})),
    )
    .await?;
    let files = result["result"]
        .as_array()
        .with_context(|| result.to_string())?;
    assert_eq!(files.len(), 3 + usize::from(cfg!(unix)), "{result}");
    for file in files {
        assert_eq!(file["status"], "added");
        let path = file["path"].as_str().context("missing path")?;
        let response = send_rpc(
            &mut ws,
            4,
            "workspace.file_diff",
            Some(json!({"workspace_id":id,"path":path})),
        )
        .await?;
        let diff = &response["result"];
        assert_eq!(&diff["file"], file, "{response}");
        if path == "bytes" {
            assert!(file["added"].is_null());
            assert_eq!(diff["sizes"], json!([0, 3]));
        } else {
            let expected = match path {
                "new.txt" => "+one\n+two",
                "nested/file name" => "+nested",
                "link" => "+../outside",
                _ => anyhow::bail!("unexpected path {path}"),
            };
            assert_eq!(file["added"], expected.lines().count());
            assert_eq!(file["removed"], 0);
            let text = diff["patch"].as_str().context("missing patch")?;
            assert!(
                text.contains(expected) && !text.contains("private content"),
                "{text}"
            );
        }
    }
    let ignored = send_rpc(
        &mut ws,
        5,
        "workspace.file_diff",
        Some(json!({"workspace_id":id,"path":"ignored"})),
    )
    .await?;
    assert_eq!(ignored["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    assert_eq!(std::fs::read(repo.join(".git/index"))?, index);
    assert_eq!(std::fs::read(repo.join("new.txt"))?, b"one\ntwo");
    Ok(())
}

async fn diff_fixture(
    harness: &SessionTestHarness,
    repo: &Path,
) -> anyhow::Result<(WsClient, Value)> {
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let id = added["result"]["workspace"]["id"].clone();
    Ok((ws, id))
}

async fn summaries(ws: &mut WsClient, id: &Value) -> anyhow::Result<Vec<Value>> {
    let response = send_rpc(ws, 3, "workspace.diff", Some(json!({"workspace_id":id}))).await?;
    response["result"]
        .as_array()
        .cloned()
        .with_context(|| response.to_string())
}

#[tokio::test]
async fn workspace_diff_unborn_includes_index_and_untracked() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(repo.join("staged"), "one")?;
    git(&repo, &["add", "staged"])?;
    std::fs::write(repo.join("new"), "two")?;
    let (mut ws, id) = diff_fixture(&harness, &repo).await?;
    let files = summaries(&mut ws, &id).await?;
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .all(|f| f["status"] == "added" && f["added"] == 1)
    );
    Ok(())
}

#[tokio::test]
async fn workspace_diff_dash_is_a_file() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(repo.join("base"), "base")?;
    commit(&repo)?;
    std::fs::write(repo.join("-"), "dash\n")?;
    let (mut ws, id) = diff_fixture(&harness, &repo).await?;
    let response = send_rpc(
        &mut ws,
        4,
        "workspace.file_diff",
        Some(json!({"workspace_id":id,"path":"-"})),
    )
    .await?;
    assert!(
        response["result"]["patch"]
            .as_str()
            .is_some_and(|p| p.contains("+dash")),
        "{response}"
    );
    Ok(())
}

// APFS on macOS rejects non-UTF-8 filenames at the VFS layer (EILSEQ).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn workspace_diff_odd_paths_stay_visible() -> anyhow::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let tracked = repo.join(std::ffi::OsStr::from_bytes(b"old\xff"));
    std::fs::write(&tracked, "base")?;
    commit(&repo)?;
    std::fs::write(&tracked, "updated")?;
    std::fs::write(repo.join(std::ffi::OsStr::from_bytes(b"new\xff")), "odd")?;
    std::fs::write(repo.join("normal"), "ok")?;
    let (mut ws, id) = diff_fixture(&harness, &repo).await?;
    let files = summaries(&mut ws, &id).await?;
    assert_eq!(files.len(), 3);
    assert_eq!(
        files
            .iter()
            .filter(|f| f["unavailable"].is_string())
            .count(),
        2
    );
    assert!(
        files
            .iter()
            .any(|f| f["path"] == "normal" && f["added"] == 1)
    );
    Ok(())
}

#[tokio::test]
async fn workspace_diff_defers_counts_after_two_mib() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let contents = vec![b'x'; 512 * 1024];
    for i in 0..5 {
        std::fs::write(repo.join(format!("text{i}")), &contents)?;
    }
    let (mut ws, id) = diff_fixture(&harness, &repo).await?;
    let first = summaries(&mut ws, &id).await?;
    assert_eq!(first.len(), 5);
    assert_eq!(first.iter().filter(|f| f["added"] == 1).count(), 4);
    assert_eq!(first[4]["unavailable"], "Refresh limit");
    assert_eq!(summaries(&mut ws, &id).await?[4]["added"], 1);
    Ok(())
}

#[tokio::test]
async fn workspace_diff_bounds_work_and_reuses_counts() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(repo.join("base"), "base")?;
    commit(&repo)?;
    std::fs::File::create(repo.join("big"))?.set_len(if cfg!(unix) {
        4_u64 << 30
    } else {
        1_048_577
    })?;
    for i in 0..5000 {
        std::fs::write(repo.join(format!("file{i:04}")), "ok")?;
    }
    let (mut ws, id) = diff_fixture(&harness, &repo).await?;
    let first = summaries(&mut ws, &id).await?;
    assert_eq!(first.len(), 5001);
    assert!(first[0]["unavailable"].is_string());
    assert_eq!(first.iter().filter(|f| f["added"] == 1).count(), 16);
    let second = summaries(&mut ws, &id).await?;
    assert_eq!(second.iter().filter(|f| f["added"] == 1).count(), 32);
    assert_eq!(first[1], second[1]);
    let response = send_rpc(
        &mut ws,
        4,
        "workspace.file_diff",
        Some(json!({"workspace_id":id,"path":"big"})),
    )
    .await?;
    assert_eq!(response["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    std::fs::write(repo.join("file0000"), "edited")?;
    assert_ne!(
        second[1]["revision"],
        summaries(&mut ws, &id).await?[1]["revision"]
    );
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "test@zaino.local")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "test@zaino.local")
        .output()?;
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
#[expect(
    clippy::too_many_lines,
    reason = "Linear branch create and list scenario over a cloned fixture repo (158/150 lines)"
)]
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
    let expected_root = dunce::canonicalize(root.join("data/workspaces"))?;
    assert!(path.starts_with(expected_root));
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

#[tokio::test]
async fn legacy_unpinned_workspace_is_pinned_by_readd_and_creates_worktree() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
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
    let ws_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("workspace id")?
        .to_owned();
    drop(ws);

    // Strip common_dirs to simulate a legacy workspaces.json created before pinning.
    let registry_path = harness.tmp.path().join("data/workspaces.json");
    let mut registry: Value = serde_json::from_slice(&std::fs::read(&registry_path)?)?;
    registry
        .as_object_mut()
        .context("registry object")?
        .remove("common_dirs");
    std::fs::write(&registry_path, serde_json::to_vec_pretty(&registry)?)?;

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let unpinned = send_rpc(
        &mut ws,
        2,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": ws_id,
            "branch": "before-readd",
            "new_branch": true,
        })),
    )
    .await?;
    assert!(unpinned["error"].is_null(), "{unpinned}");
    let failed = notification(&mut ws, "workspace.changed").await?;
    assert!(
        failed["error"]
            .as_str()
            .unwrap_or_default()
            .contains("add the Workspace again to pin its repository"),
        "{failed}"
    );

    let readded = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    assert_eq!(readded["result"]["workspace"]["id"], ws_id, "{readded}");

    let created = send_rpc(
        &mut ws,
        4,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": ws_id,
            "branch": "after-readd",
            "new_branch": true,
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let changed = notification(&mut ws, "workspace.changed").await?;
    assert!(changed["error"].is_null(), "{changed}");
    assert_eq!(changed["workspace"]["branch"], "after-readd", "{changed}");

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_refuses_forged_gitdir_file_pointing_at_another_repo() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let other_repo = harness.tmp.path().join("other-repo");
    init_git_repo(&other_repo)?;
    git(
        &other_repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let forged_main = harness.tmp.path().join("forged-main");
    std::fs::create_dir_all(&forged_main)?;
    std::fs::write(
        forged_main.join(".git"),
        format!("gitdir: {}\n", other_repo.join(".git").display()),
    )?;

    let real_wt = harness.tmp.path().join("real-wt");
    git(
        &other_repo,
        &[
            "worktree",
            "add",
            "-b",
            "real-wt",
            "--",
            real_wt.to_str().context("real_wt path")?,
            "HEAD",
        ],
    )?;
    let forged_wt = harness.tmp.path().join("forged-wt");
    std::fs::create_dir_all(&forged_wt)?;
    std::fs::write(
        forged_wt.join(".git"),
        format!(
            "gitdir: {}\n",
            other_repo.join(".git/worktrees/real-wt").display()
        ),
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    for (path, idx) in [(&forged_main, 2), (&forged_wt, 3)] {
        let resp = send_rpc(
            &mut ws,
            idx,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": path})),
        )
        .await?;
        assert!(
            resp["error"].is_object(),
            "expected forged .git file at {} to be refused: {resp}",
            path.display()
        );
    }

    let listed = send_rpc(&mut ws, 4, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(listed["result"]["workspaces"], json!([]), "{listed}");

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_accepts_plain_repo_linked_worktree_submodule_and_separate_git_dir()
-> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let commit_args = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "init",
    ];

    let plain = harness.tmp.path().join("plain");
    init_git_repo(&plain)?;
    git(&plain, &commit_args)?;

    let linked = harness.tmp.path().join("linked-wt");
    git(
        &plain,
        &[
            "worktree",
            "add",
            "-b",
            "linked",
            "--",
            linked.to_str().context("linked path")?,
            "HEAD",
        ],
    )?;

    let sub_origin = harness.tmp.path().join("sub-origin");
    init_git_repo(&sub_origin)?;
    git(&sub_origin, &commit_args)?;
    let super_repo = harness.tmp.path().join("super");
    init_git_repo(&super_repo)?;
    git(&super_repo, &commit_args)?;
    git(
        &super_repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub_origin.to_str().context("sub_origin path")?,
            "libs/sub",
        ],
    )?;
    let submodule = super_repo.join("libs/sub");

    let separate_git = harness.tmp.path().join("separate-git");
    let separate_work = harness.tmp.path().join("separate-work");
    git(
        harness.tmp.path(),
        &[
            "init",
            "--separate-git-dir",
            separate_git.to_str().context("separate_git path")?,
            separate_work.to_str().context("separate_work path")?,
        ],
    )?;
    let canonical_separate_work = dunce::canonicalize(&separate_work)?;
    git(
        &separate_git,
        &[
            "config",
            "core.worktree",
            canonical_separate_work
                .to_str()
                .context("canonical_separate_work path")?,
        ],
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let plain_resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": plain})),
    )
    .await?;
    assert!(plain_resp["error"].is_null(), "{plain_resp}");

    let linked_common = dunce::canonicalize(plain.join(".git"))?;
    let linked_resp = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": linked,
            "confirmed_common_dir": linked_common.display().to_string(),
        })),
    )
    .await?;
    assert!(linked_resp["error"].is_null(), "{linked_resp}");

    let sub_resp = send_rpc(
        &mut ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": submodule})),
    )
    .await?;
    assert!(sub_resp["error"].is_null(), "{sub_resp}");
    let sub_id = sub_resp["result"]["workspace"]["id"]
        .as_str()
        .context("submodule workspace id")?
        .to_owned();

    let sub_readd = send_rpc(
        &mut ws,
        5,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": submodule})),
    )
    .await?;
    assert_eq!(
        sub_readd["result"]["workspace"]["id"], sub_id,
        "{sub_readd}"
    );

    let separate_resp = send_rpc(
        &mut ws,
        6,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": separate_work})),
    )
    .await?;
    assert!(separate_resp["error"].is_null(), "{separate_resp}");
    let separate_id = separate_resp["result"]["workspace"]["id"]
        .as_str()
        .context("separate workspace id")?
        .to_owned();

    let separate_readd = send_rpc(
        &mut ws,
        7,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": separate_work})),
    )
    .await?;
    assert_eq!(
        separate_readd["result"]["workspace"]["id"], separate_id,
        "{separate_readd}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a linked worktree folder"
)]
async fn add_refuses_moved_linked_worktree_and_mentions_repair() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let original_wt = harness.tmp.path().join("wt-original");
    let moved_wt = harness.tmp.path().join("wt-moved");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "moved-branch",
            "--",
            original_wt.to_str().context("original_wt path")?,
            "HEAD",
        ],
    )?;
    std::fs::rename(&original_wt, &moved_wt)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": moved_wt})),
    )
    .await?;
    let msg = resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        resp["error"].is_object() && msg.contains("git worktree repair"),
        "expected refusal mentioning `git worktree repair`: {resp}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_refuses_tampered_commondir_fake_admin_dir_and_symlink() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let other_repo = harness.tmp.path().join("other-repo");
    init_git_repo(&other_repo)?;
    git(
        &other_repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    // 1. .git directory containing an agent-written commondir file.
    let dir_commondir = harness.tmp.path().join("dir-commondir");
    init_git_repo(&dir_commondir)?;
    std::fs::write(
        dir_commondir.join(".git/commondir"),
        format!("{}\n", other_repo.join(".git").display()),
    )?;

    // 2. Fake admin dir inside the checkout with matching gitdir back-reference and commondir.
    let fake_admin_checkout = harness.tmp.path().join("fake-admin-checkout");
    let fake_admin = fake_admin_checkout.join("fake-admin");
    std::fs::create_dir_all(fake_admin.join("objects"))?;
    std::fs::create_dir_all(fake_admin.join("refs"))?;
    std::fs::write(fake_admin.join("HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(
        fake_admin.join("commondir"),
        format!("{}\n", other_repo.join(".git").display()),
    )?;
    std::fs::write(
        fake_admin.join("gitdir"),
        format!("{}\n", fake_admin_checkout.join(".git").display()),
    )?;
    std::fs::write(
        fake_admin_checkout.join(".git"),
        format!("gitdir: {}\n", fake_admin.display()),
    )?;

    // 3. Previously registered workspace tampered before re-add.
    let readd_tampered = harness.tmp.path().join("readd-tampered");
    init_git_repo(&readd_tampered)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let registered = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": readd_tampered})),
    )
    .await?;
    assert!(registered["error"].is_null(), "{registered}");
    std::fs::write(
        readd_tampered.join(".git/commondir"),
        format!("{}\n", other_repo.join(".git").display()),
    )?;

    for (next_id, path) in (3..).zip([&dir_commondir, &fake_admin_checkout, &readd_tampered]) {
        let resp = send_rpc(
            &mut ws,
            next_id,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": path})),
        )
        .await?;
        assert!(
            resp["error"].is_object(),
            "expected tampered checkout at {} to be refused: {resp}",
            path.display()
        );
    }

    #[cfg(unix)]
    {
        let symlink_checkout = harness.tmp.path().join("symlink-checkout");
        std::fs::create_dir_all(&symlink_checkout)?;
        std::os::unix::fs::symlink(other_repo.join(".git"), symlink_checkout.join(".git"))?;
        let resp = send_rpc(
            &mut ws,
            6,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": symlink_checkout})),
        )
        .await?;
        assert!(
            resp["error"].is_object(),
            "expected symlinked .git to be refused: {resp}"
        );
    }

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_refuses_separate_git_dir_without_core_worktree_and_foreign_git_file_targets()
-> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let commit_args = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "init",
    ];

    // 1. Separate-git-dir B without core.worktree, and checkout A pointing at B.gitdir.
    let store_b = harness.tmp.path().join("store/B.gitdir");
    std::fs::create_dir_all(store_b.parent().context("store parent")?)?;
    let repo_b = harness.tmp.path().join("B");
    git(
        harness.tmp.path(),
        &[
            "init",
            "--separate-git-dir",
            store_b.to_str().context("store_b path")?,
            repo_b.to_str().context("repo_b path")?,
        ],
    )?;

    let repo_a = harness.tmp.path().join("A");
    std::fs::create_dir_all(&repo_a)?;
    std::fs::write(
        repo_a.join(".git"),
        format!("gitdir: {}\n", store_b.display()),
    )?;

    // 2. Include-supplied core.worktree must not satisfy --no-includes.
    let include_git = harness.tmp.path().join("store/included.gitdir");
    let include_work = harness.tmp.path().join("included-work");
    git(
        harness.tmp.path(),
        &[
            "init",
            "--separate-git-dir",
            include_git.to_str().context("include_git path")?,
            include_work.to_str().context("include_work path")?,
        ],
    )?;
    let inc_file = harness.tmp.path().join("store/inc.gitconfig");
    std::fs::write(
        &inc_file,
        format!("[core]\n\tworktree = {}\n", include_work.display()),
    )?;
    git(
        &include_git,
        &[
            "config",
            "include.path",
            inc_file.to_str().context("inc_file path")?,
        ],
    )?;

    // 3. Checkout pointing at a registered submodule's modules dir from another checkout.
    let sub_origin = harness.tmp.path().join("sub-origin");
    init_git_repo(&sub_origin)?;
    git(&sub_origin, &commit_args)?;
    let super_repo = harness.tmp.path().join("super");
    init_git_repo(&super_repo)?;
    git(&super_repo, &commit_args)?;
    git(
        &super_repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub_origin.to_str().context("sub_origin path")?,
            "libs/sub",
        ],
    )?;
    let sub_hijack = harness.tmp.path().join("sub-hijack");
    std::fs::create_dir_all(&sub_hijack)?;
    std::fs::write(
        sub_hijack.join(".git"),
        format!(
            "gitdir: {}\n",
            super_repo.join(".git/modules/libs/sub").display()
        ),
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let b_resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_b})),
    )
    .await?;
    let b_msg = b_resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        b_resp["error"].is_object()
            && b_msg.contains("core.worktree")
            && b_msg.contains("git --git-dir="),
        "expected actionable core.worktree refusal for separate-git-dir repo: {b_resp}"
    );

    for (next_id, path) in (3..).zip([&repo_a, &include_work, &sub_hijack]) {
        let resp = send_rpc(
            &mut ws,
            next_id,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": path})),
        )
        .await?;
        assert!(
            resp["error"].is_object(),
            "expected foreign/unpinned gitdir target at {} to be refused: {resp}",
            path.display()
        );
    }

    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn add_refuses_symlinked_worktree_backref_and_accepts_symlinked_parent_of_real_worktree()
-> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo_b = harness.tmp.path().join("repo-b");
    init_git_repo(&repo_b)?;
    git(
        &repo_b,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    // 1. Stale worktree admin entry whose recorded path is replaced by a symlink to A.
    let wt_stale = harness.tmp.path().join("wt-stale");
    git(
        &repo_b,
        &[
            "worktree",
            "add",
            "-b",
            "stale-wt",
            "--",
            wt_stale.to_str().context("wt_stale path")?,
            "HEAD",
        ],
    )?;
    std::fs::remove_dir_all(&wt_stale)?;

    let repo_a = harness.tmp.path().join("repo-a");
    std::fs::create_dir_all(&repo_a)?;
    std::os::unix::fs::symlink(&repo_a, &wt_stale)?;
    std::fs::write(
        repo_a.join(".git"),
        format!(
            "gitdir: {}\n",
            repo_b.join(".git/worktrees/wt-stale").display()
        ),
    )?;

    // 2. Real linked worktree added via a symlinked parent path.
    let real_parent = harness.tmp.path().join("real-parent");
    std::fs::create_dir_all(&real_parent)?;
    let real_wt = real_parent.join("wt-real");
    git(
        &repo_b,
        &[
            "worktree",
            "add",
            "-b",
            "real-wt",
            "--",
            real_wt.to_str().context("real_wt path")?,
            "HEAD",
        ],
    )?;
    let symlink_parent = harness.tmp.path().join("symlink-parent");
    std::os::unix::fs::symlink(&real_parent, &symlink_parent)?;
    let symlinked_wt_path = symlink_parent.join("wt-real");

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let repo_b_resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_b})),
    )
    .await?;
    assert!(repo_b_resp["error"].is_null(), "{repo_b_resp}");

    let takeover_resp = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_a})),
    )
    .await?;
    assert!(
        takeover_resp["error"].is_object(),
        "expected symlinked worktree back-reference takeover to be refused: {takeover_resp}"
    );

    let legit_common = dunce::canonicalize(repo_b.join(".git"))?;
    let legit_resp = send_rpc(
        &mut ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": symlinked_wt_path,
            "confirmed_common_dir": legit_common.display().to_string(),
        })),
    )
    .await?;
    assert!(
        legit_resp["error"].is_null(),
        "expected real linked worktree accessed via symlinked parent to be accepted: {legit_resp}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_requires_confirmation_for_stale_reclaimed_linked_worktree_and_pins_when_confirmed()
-> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo_b = harness.tmp.path().join("repo-b");
    init_git_repo(&repo_b)?;
    git(
        &repo_b,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let wt_reclaimed = harness.tmp.path().join("wt-reclaimed");
    git(
        &repo_b,
        &[
            "worktree",
            "add",
            "-b",
            "reclaimed-wt",
            "--",
            wt_reclaimed.to_str().context("wt_reclaimed path")?,
            "HEAD",
        ],
    )?;
    std::fs::remove_dir_all(&wt_reclaimed)?;
    std::fs::create_dir_all(&wt_reclaimed)?;
    std::fs::write(
        wt_reclaimed.join(".git"),
        format!(
            "gitdir: {}\n",
            repo_b.join(".git/worktrees/wt-reclaimed").display()
        ),
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let unconfirmed = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": wt_reclaimed})),
    )
    .await?;
    assert_eq!(unconfirmed["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    let data = &unconfirmed["error"]["data"];
    assert_eq!(data["kind"], "confirm_common_dir", "{unconfirmed}");
    let expected_common = dunce::canonicalize(repo_b.join(".git"))?;
    let expected_git = dunce::canonicalize(repo_b.join(".git/worktrees/wt-reclaimed"))?;
    let expected_path = dunce::canonicalize(&wt_reclaimed)?;
    assert_eq!(data["common_dir"], expected_common.display().to_string());
    assert_eq!(data["git_dir"], expected_git.display().to_string());
    assert_eq!(data["path"], expected_path.display().to_string());
    assert!(
        data["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{unconfirmed}"
    );

    let listed = send_rpc(&mut ws, 3, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(
        listed["result"]["workspaces"].as_array().map(Vec::len),
        Some(0),
        "{listed}"
    );

    let wrong = send_rpc(
        &mut ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_reclaimed,
            "confirmed_common_dir": harness.tmp.path().join("wrong/.git")
        })),
    )
    .await?;
    assert_eq!(wrong["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    assert_eq!(wrong["error"]["data"]["kind"], "confirm_common_dir");

    let listed_after_wrong = send_rpc(&mut ws, 5, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(
        listed_after_wrong["result"]["workspaces"]
            .as_array()
            .map(Vec::len),
        Some(0),
        "{listed_after_wrong}"
    );

    let confirmed = send_rpc(
        &mut ws,
        6,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_reclaimed,
            "confirmed_common_dir": expected_common.display().to_string()
        })),
    )
    .await?;
    assert!(confirmed["error"].is_null(), "{confirmed}");
    assert_eq!(
        confirmed["result"]["workspace"]["path"],
        expected_path.display().to_string()
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_requires_confirmation_for_second_linked_worktree_of_registered_repo()
-> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo_a = harness.tmp.path().join("repo-a");
    init_git_repo(&repo_a)?;
    git(
        &repo_a,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let wt_a = harness.tmp.path().join("wt-a");
    git(
        &repo_a,
        &[
            "worktree",
            "add",
            "-b",
            "wt-a-branch",
            "--",
            wt_a.to_str().context("wt_a path")?,
            "HEAD",
        ],
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let root_resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_a})),
    )
    .await?;
    assert!(root_resp["error"].is_null(), "{root_resp}");
    let root_id = root_resp["result"]["workspace"]["id"]
        .as_str()
        .context("root workspace id")?;
    let root_path = root_resp["result"]["workspace"]["path"]
        .as_str()
        .context("root workspace path")?;

    let unconfirmed = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": wt_a})),
    )
    .await?;
    assert_eq!(unconfirmed["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    let data = &unconfirmed["error"]["data"];
    assert_eq!(data["kind"], "confirm_common_dir", "{unconfirmed}");
    let expected_common = dunce::canonicalize(repo_a.join(".git"))?;
    assert_eq!(data["common_dir"], expected_common.display().to_string());
    assert_eq!(data["matches_workspace"]["id"], root_id);
    assert_eq!(data["matches_workspace"]["path"], root_path);

    let confirmed = send_rpc(
        &mut ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_a,
            "confirmed_common_dir": expected_common.display().to_string()
        })),
    )
    .await?;
    assert!(confirmed["error"].is_null(), "{confirmed}");
    let wt_id = confirmed["result"]["workspace"]["id"]
        .as_str()
        .context("wt workspace id")?
        .to_owned();
    drop(ws);
    harness.handle.shutdown().await;

    let registry: Value = serde_json::from_slice(&std::fs::read(
        harness.tmp.path().join("data/workspaces.json"),
    )?)?;
    assert_eq!(
        registry["common_dirs"][&wt_id],
        registry["common_dirs"][root_id]
    );
    Ok(())
}

#[tokio::test]
async fn add_requires_confirmation_for_reclaimed_worktree_of_registered_repo() -> anyhow::Result<()>
{
    let harness = SessionTestHarness::start().await?;
    let repo_b = harness.tmp.path().join("repo-b");
    init_git_repo(&repo_b)?;
    git(
        &repo_b,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let wt_reclaimed = harness.tmp.path().join("wt-reclaimed");
    git(
        &repo_b,
        &[
            "worktree",
            "add",
            "-b",
            "reclaimed-wt",
            "--",
            wt_reclaimed.to_str().context("wt_reclaimed path")?,
            "HEAD",
        ],
    )?;
    std::fs::remove_dir_all(&wt_reclaimed)?;
    std::fs::create_dir_all(&wt_reclaimed)?;
    std::fs::write(
        wt_reclaimed.join(".git"),
        format!(
            "gitdir: {}\n",
            repo_b.join(".git/worktrees/wt-reclaimed").display()
        ),
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    // Make the managed checkout (ws-10) sort before the main Workspace (ws-9).
    for n in 1..=8 {
        let path = harness.tmp.path().join(format!("other-{n}"));
        init_git_repo(&path)?;
        let added = send_rpc(
            &mut ws,
            10 + n,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": path})),
        )
        .await?;
        assert!(added["error"].is_null(), "{added}");
    }
    let root_resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_b})),
    )
    .await?;
    assert!(root_resp["error"].is_null(), "{root_resp}");
    let root_id = root_resp["result"]["workspace"]["id"]
        .as_str()
        .context("root workspace id")?;
    let root_path = root_resp["result"]["workspace"]["path"]
        .as_str()
        .context("root workspace path")?;

    let created = send_rpc(
        &mut ws,
        20,
        "workspace.create_worktree",
        Some(json!({"workspace_id": root_id, "branch": "managed", "new_branch": true})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let changed = notification(&mut ws, "workspace.changed").await?;
    assert_eq!(changed["workspace"]["id"], "ws-10");

    let unconfirmed = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": wt_reclaimed})),
    )
    .await?;
    assert_eq!(unconfirmed["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    let data = &unconfirmed["error"]["data"];
    assert_eq!(data["kind"], "confirm_common_dir", "{unconfirmed}");
    let expected_common = dunce::canonicalize(repo_b.join(".git"))?;
    let expected_path = dunce::canonicalize(&wt_reclaimed)?;
    assert_eq!(data["common_dir"], expected_common.display().to_string());
    assert_eq!(data["matches_workspace"]["id"], root_id);
    assert_eq!(data["matches_workspace"]["path"], root_path);

    let wrong = send_rpc(
        &mut ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_reclaimed,
            "confirmed_common_dir": harness.tmp.path().join("wrong/.git")
        })),
    )
    .await?;
    assert_eq!(wrong["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    assert_eq!(wrong["error"]["data"]["kind"], "confirm_common_dir");

    let listed_before_confirm = send_rpc(&mut ws, 5, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(
        listed_before_confirm["result"]["workspaces"]
            .as_array()
            .map(Vec::len),
        Some(10),
        "{listed_before_confirm}"
    );

    let confirmed = send_rpc(
        &mut ws,
        6,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_reclaimed,
            "confirmed_common_dir": expected_common.display().to_string()
        })),
    )
    .await?;
    assert!(confirmed["error"].is_null(), "{confirmed}");
    assert_eq!(
        confirmed["result"]["workspace"]["path"],
        expected_path.display().to_string()
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a worktree folder aside"
)]
async fn readd_checks_the_live_common_dir_without_changing_the_pin() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let path = harness.tmp.path().join("repo-a");
    init_git_repo(&path)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let params = json!({"path": path});
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(params.clone())).await?;
    assert!(added["error"].is_null(), "{added}");
    let file = harness.tmp.path().join("data/workspaces.json");
    let original = std::fs::read(&file)?;
    let repeated = send_rpc(&mut ws, 3, METHOD_WORKSPACE_ADD, Some(params.clone())).await?;
    assert_eq!(repeated["result"], added["result"]);

    let other = harness.tmp.path().join("repo-b");
    init_git_repo(&other)?;
    std::fs::write(other.join("file"), "fixture")?;
    commit(&other)?;
    std::fs::rename(&path, harness.tmp.path().join("original"))?;
    git(
        &other,
        &[
            "worktree",
            "add",
            "--detach",
            "--",
            path.to_str().context("checkout path")?,
            "HEAD",
        ],
    )?;

    let refused = send_rpc(&mut ws, 4, METHOD_WORKSPACE_ADD, Some(params)).await?;
    assert_eq!(refused["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    assert_eq!(
        refused["error"]["message"],
        "The Git common directory for this Workspace has changed since registration."
    );
    assert!(refused["error"]["data"].is_null());
    assert_eq!(std::fs::read(file)?, original);
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn legacy_repin_of_linked_worktree_requires_confirmation() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo-legacy");
    init_git_repo(&repo)?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let wt_legacy = harness.tmp.path().join("wt-legacy");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "legacy-wt",
            "--",
            wt_legacy.to_str().context("wt_legacy path")?,
            "HEAD",
        ],
    )?;

    let expected_common = dunce::canonicalize(repo.join(".git"))?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_legacy,
            "confirmed_common_dir": expected_common.display().to_string()
        })),
    )
    .await?;
    assert!(added["error"].is_null(), "{added}");
    let wt_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("wt_id")?
        .to_owned();
    drop(ws);

    let registry_path = harness.tmp.path().join("data/workspaces.json");
    let mut registry: Value = serde_json::from_slice(&std::fs::read(&registry_path)?)?;
    registry
        .as_object_mut()
        .context("registry object")?
        .remove("common_dirs");
    std::fs::write(&registry_path, serde_json::to_vec_pretty(&registry)?)?;

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let unconfirmed = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": wt_legacy})),
    )
    .await?;
    assert_eq!(unconfirmed["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    assert_eq!(
        unconfirmed["error"]["data"]["kind"], "confirm_common_dir",
        "{unconfirmed}"
    );
    assert!(
        unconfirmed["error"]["data"]["matches_workspace"].is_null(),
        "{unconfirmed}"
    );

    let after_refusal: Value = serde_json::from_slice(&std::fs::read(&registry_path)?)?;
    assert!(
        after_refusal["common_dirs"].is_null()
            || after_refusal["common_dirs"].get(&wt_id).is_none(),
        "registry must stay unpinned after refused legacy re-pin: {after_refusal}"
    );

    let confirmed = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": wt_legacy,
            "confirmed_common_dir": expected_common.display().to_string()
        })),
    )
    .await?;
    assert!(confirmed["error"].is_null(), "{confirmed}");
    let after_confirm: Value = serde_json::from_slice(&std::fs::read(&registry_path)?)?;
    assert_eq!(
        after_confirm["common_dirs"][&wt_id],
        expected_common.display().to_string()
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn add_refuses_relative_linked_worktree_backref_and_mentions_repair() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let wt = harness.tmp.path().join("wt-rel");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "rel-branch",
            "--",
            wt.to_str().context("wt path")?,
            "HEAD",
        ],
    )?;
    std::fs::write(
        repo.join(".git/worktrees/wt-rel/gitdir"),
        "../../../wt-rel/.git\n",
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let resp = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path": wt}))).await?;
    let msg = resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        resp["error"].is_object()
            && msg.contains("Relative linked worktree back-references")
            && msg.contains("git worktree repair"),
        "expected relative backref refusal mentioning git worktree repair: {resp}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn add_refuses_separate_git_dir_core_worktree_with_symlink_or_parent_traversal()
-> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let separate_git = harness.tmp.path().join("separate-git");
    let separate_work = harness.tmp.path().join("separate-work");
    git(
        harness.tmp.path(),
        &[
            "init",
            "--separate-git-dir",
            separate_git.to_str().context("separate_git path")?,
            separate_work.to_str().context("separate_work path")?,
        ],
    )?;

    let symlink_work = harness.tmp.path().join("symlink-work");
    std::os::unix::fs::symlink(&separate_work, &symlink_work)?;
    git(
        &separate_git,
        &[
            "config",
            "core.worktree",
            symlink_work.to_str().context("symlink_work path")?,
        ],
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let symlink_resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": separate_work})),
    )
    .await?;
    let msg = symlink_resp["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        symlink_resp["error"].is_object()
            && msg.contains("must not contain parent traversal or symlink components"),
        "expected symlinked core.worktree refusal: {symlink_resp}"
    );

    git(
        &separate_git,
        &["config", "core.worktree", "../separate-work"],
    )?;
    let parent_resp = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": separate_work})),
    )
    .await?;
    let parent_msg = parent_resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        parent_resp["error"].is_object()
            && parent_msg.contains("must not contain parent traversal or symlink components"),
        "expected parent-traversal core.worktree refusal: {parent_resp}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

// APFS on macOS rejects non-UTF-8 filenames at the VFS layer (EILSEQ).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn add_refuses_non_utf8_common_dir_on_unix() -> anyhow::Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let harness = SessionTestHarness::start().await?;
    let non_utf8_repo = harness
        .tmp
        .path()
        .join(OsStr::from_bytes(b"repo-non-utf8-\xff"));
    init_git_repo(&non_utf8_repo)?;
    git(
        &non_utf8_repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ],
    )?;

    let wt_utf8 = harness.tmp.path().join("wt-utf8");
    let wt_utf8_str = wt_utf8.to_str().context("wt_utf8 path")?;
    let out = std::process::Command::new("git")
        .current_dir(&non_utf8_repo)
        .args([
            "worktree",
            "add",
            "-b",
            "non-utf8-wt",
            "--",
            wt_utf8_str,
            "HEAD",
        ])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git worktree add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let resp = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": wt_utf8})),
    )
    .await?;
    assert_eq!(resp["error"]["code"], zaino_protocol::DOMAIN_ERROR);
    assert!(resp["error"]["data"].is_null(), "{resp}");
    assert!(
        resp["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("UTF-8")),
        "{resp}"
    );

    let listed = send_rpc(&mut ws, 3, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(
        listed["result"]["workspaces"].as_array().map(Vec::len),
        Some(0),
        "{listed}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

fn read_workspace_registry(harness: &SessionTestHarness) -> anyhow::Result<Value> {
    let raw = std::fs::read(harness.tmp.path().join("data/workspaces.json"))?;
    Ok(serde_json::from_slice(&raw)?)
}

fn shell_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "/")
        .replace('\'', "'\\''")
}

#[tokio::test]
async fn workspace_add_records_github_remote_for_https_and_ssh() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;

    let https_repo = harness.tmp.path().join("https-repo");
    init_git_repo(&https_repo)?;
    std::fs::write(https_repo.join("plain"), "fixture\n")?;
    std::fs::write(
        https_repo.join(".gitattributes"),
        "plain filter=Hostile -text\n",
    )?;
    commit(&https_repo)?;
    git(
        &https_repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ],
    )?;

    // Hostile Git configuration must not run during remote reading or worktree creation.
    let filter_marker = harness.tmp.path().join("filter-ran");
    let filter_command = format!("echo ran > '{}'; cat", shell_path(&filter_marker));
    for key in [
        "filter.Hostile.clean",
        "filter.Hostile.smudge",
        "filter.Hostile.process",
    ] {
        git(&https_repo, &["config", key, &filter_command])?;
    }
    git(&https_repo, &["config", "filter.Hostile.required", "true"])?;
    let askpass_marker = harness.tmp.path().join("askpass-ran");
    let askpass_script = harness.tmp.path().join("askpass.sh");
    std::fs::write(
        &askpass_script,
        format!("#!/bin/sh\necho ran > '{}'\n", shell_path(&askpass_marker)),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&askpass_script)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&askpass_script, perms)?;
    }
    git(
        &https_repo,
        &[
            "config",
            "core.askPass",
            askpass_script.to_str().context("askpass path")?,
        ],
    )?;
    let helper_marker = harness.tmp.path().join("helper-ran");
    git(
        &https_repo,
        &[
            "config",
            "credential.helper",
            &format!("!echo helper-ran > '{}'", shell_path(&helper_marker)),
        ],
    )?;

    let ssh_repo = harness.tmp.path().join("ssh-repo");
    init_git_repo(&ssh_repo)?;
    git(
        &ssh_repo,
        &["remote", "add", "origin", "git@github.com:acme/widget.git"],
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let https_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": https_repo})),
    )
    .await?;
    assert!(https_added["error"].is_null(), "{https_added}");
    let https_id = https_added["result"]["workspace"]["id"]
        .as_str()
        .context("https workspace id")?;
    let ssh_added = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": ssh_repo})),
    )
    .await?;
    assert!(ssh_added["error"].is_null(), "{ssh_added}");
    let ssh_id = ssh_added["result"]["workspace"]["id"]
        .as_str()
        .context("ssh workspace id")?;

    let registry = read_workspace_registry(&harness)?;
    for id in [https_id, ssh_id] {
        assert_eq!(
            registry["github_remotes"][id]["host"], "github.com",
            "{registry}"
        );
        assert_eq!(
            registry["github_remotes"][id]["repository"], "acme/widget",
            "{registry}"
        );
    }

    // Managed worktrees record the same GitHub repository.
    let created = send_rpc(
        &mut ws,
        4,
        "workspace.create_worktree",
        Some(json!({"workspace_id": https_id, "branch": "github-remote", "new_branch": true})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let changed = notification(&mut ws, "workspace.changed").await?;
    let worktree_id = changed["workspace"]["id"]
        .as_str()
        .context("worktree workspace id")?;
    let registry = read_workspace_registry(&harness)?;
    assert_eq!(
        registry["github_remotes"][worktree_id]["host"], "github.com",
        "{registry}"
    );
    assert_eq!(
        registry["github_remotes"][worktree_id]["repository"], "acme/widget",
        "{registry}"
    );

    assert!(
        !filter_marker.exists(),
        "Git filter ran during registration"
    );
    assert!(
        !askpass_marker.exists(),
        "Git askpass ran during registration"
    );
    assert!(
        !helper_marker.exists(),
        "Git credential helper ran during registration"
    );

    let archived = send_rpc(
        &mut ws,
        5,
        "workspace.archive",
        Some(json!({"workspace_id": worktree_id, "force": true})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    let registry = read_workspace_registry(&harness)?;
    assert!(
        registry
            .get("github_remotes")
            .and_then(|remotes| remotes.get(worktree_id))
            .is_none(),
        "archived Worktree kept GitHub remote: {registry}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn workspace_add_records_github_enterprise_host() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("enterprise-repo");
    init_git_repo(&repo)?;
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.example.com/acme/widget.git",
        ],
    )?;
    let ssh_repo = harness.tmp.path().join("enterprise-ssh-repo");
    init_git_repo(&ssh_repo)?;
    git(
        &ssh_repo,
        &[
            "remote",
            "add",
            "origin",
            "ssh://git@github.example.com:2222/acme/widget.git",
        ],
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let https = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    assert!(https["error"].is_null(), "{https}");
    let ssh = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": ssh_repo})),
    )
    .await?;
    assert!(ssh["error"].is_null(), "{ssh}");

    let registry = read_workspace_registry(&harness)?;
    for response in [&https, &ssh] {
        let id = response["result"]["workspace"]["id"]
            .as_str()
            .context("workspace id")?;
        assert_eq!(
            registry["github_remotes"][id]["host"], "github.example.com",
            "{registry}"
        );
        assert_eq!(
            registry["github_remotes"][id]["repository"], "acme/widget",
            "{registry}"
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn workspace_add_without_github_remote_records_no_repository() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let no_remote = harness.tmp.path().join("no-remote");
    init_git_repo(&no_remote)?;
    let non_github = harness.tmp.path().join("non-github");
    init_git_repo(&non_github)?;
    git(
        &non_github,
        &[
            "remote",
            "add",
            "origin",
            "https://gitlab.com/acme/widget.git",
        ],
    )?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    for (id, path) in [(2, &no_remote), (3, &non_github)] {
        let added = send_rpc(
            &mut ws,
            id,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": path})),
        )
        .await?;
        assert!(added["error"].is_null(), "{added}");
        let ws_id = added["result"]["workspace"]["id"]
            .as_str()
            .context("workspace id")?;
        let registry = read_workspace_registry(&harness)?;
        assert!(
            registry
                .get("github_remotes")
                .and_then(|remotes| remotes.get(ws_id))
                .is_none(),
            "expected no GitHub repository for {ws_id}: {registry}"
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn workspace_registry_loads_legacy_and_preserves_foreign_fields() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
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
    assert!(added["error"].is_null(), "{added}");
    let id = added["result"]["workspace"]["id"]
        .as_str()
        .context("workspace id")?
        .to_owned();
    drop(ws);

    // Simulate a legacy file without the GitHub field and with foreign fields.
    let registry_path = harness.tmp.path().join("data/workspaces.json");
    let mut registry: Value = serde_json::from_slice(&std::fs::read(&registry_path)?)?;
    registry
        .as_object_mut()
        .context("registry object")?
        .remove("github_remotes");
    let root = registry.as_object_mut().context("registry object")?;
    root.insert("foreign_top".to_owned(), json!({"keep": true}));
    registry["by_id"][&id]["foreign_workspace"] = json!({"keep": [1, 2, 3]});
    std::fs::write(&registry_path, serde_json::to_vec_pretty(&registry)?)?;

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let listed = send_rpc(&mut ws, 2, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(listed["result"]["workspaces"][0]["id"], id, "{listed}");

    // Re-adding the legacy Workspace backfills its GitHub remote and rewrites the file.
    let readded = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    assert!(readded["error"].is_null(), "{readded}");
    assert_eq!(readded["result"]["workspace"]["id"], id, "{readded}");

    let after = read_workspace_registry(&harness)?;
    assert_eq!(after["foreign_top"], json!({"keep": true}), "{after}");
    assert_eq!(
        after["by_id"][&id]["foreign_workspace"],
        json!({"keep": [1, 2, 3]}),
        "{after}"
    );
    assert_eq!(after["by_id"][&id]["id"], id, "{after}");
    assert_eq!(
        after["github_remotes"][&id]["host"], "github.com",
        "{after}"
    );
    assert_eq!(
        after["github_remotes"][&id]["repository"], "acme/widget",
        "{after}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn silent_script_announces_itself_and_can_be_cancelled() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    std::fs::write(repo.join("zaino.toml"), "[scripts]\ncheck = 'sleep 30'\n")?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let run = send_rpc(
        &mut ws,
        3,
        "workspace.run_script",
        Some(json!({"workspace_id": added["result"]["workspace"]["id"]})),
    )
    .await?;
    let started = notification(&mut ws, "script.output").await?;
    assert_eq!(started["kind"], "started");
    assert_eq!(started["operation_id"], run["result"]["operation_id"]);
    let cancelled = send_rpc(
        &mut ws,
        4,
        "workspace.cancel_operation",
        Some(run["result"].clone()),
    )
    .await?;
    assert!(cancelled["error"].is_null(), "{cancelled}");
    let finished = notification(&mut ws, "script.output").await?;
    assert_eq!(finished["error"], "Workspace script cancelled");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn archive_refusal_names_submodules_and_uncommitted_changes() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    // A gitlink without a checkout is enough for the submodule check.
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1111111111111111111111111111111111111111,libs/sub",
        ],
    )?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "gitlink",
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
    send_rpc(
        &mut ws,
        3,
        "workspace.create_worktree",
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "branch": "with-gitlink", "new_branch": true,
        })),
    )
    .await?;
    let changed = notification(&mut ws, "workspace.changed").await?;
    let workspace = &changed["workspace"];
    let path = Path::new(workspace["path"].as_str().context("worktree path")?);
    let params = json!({"workspace_id": workspace["id"]});
    let clean = send_rpc(&mut ws, 4, "workspace.archive", Some(params.clone())).await?;
    let message = clean["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("submodules"), "{clean}");
    assert!(!message.contains("uncommitted changes"), "{clean}");
    std::fs::write(path.join("pending"), "preserve this edit")?;
    let dirty = send_rpc(&mut ws, 5, "workspace.archive", Some(params)).await?;
    let message = dirty["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("submodules"), "{dirty}");
    assert!(message.contains("uncommitted changes"), "{dirty}");
    assert!(message.contains("confirmation required"), "{dirty}");
    assert!(path.join("pending").is_file());
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn legacy_worktree_search_uses_the_main_repository_without_rewriting_metadata()
-> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    register_fake_harness(&managed.harness.handle, "echo", None, vec![]);
    let created = send_rpc(
        &mut managed.ws,
        4,
        "session.create",
        Some(json!({"workspace_id": managed.id, "harness": "fake"})),
    )
    .await?;
    let session = &created["result"]["session"];
    assert_eq!(session["branch"], "feature/kept");
    assert_eq!(session["project"], "repo");
    let id = session["id"].as_str().context("Session ID")?;
    let tmp = managed.harness.tmp;
    managed.harness.handle.shutdown().await;
    let path = tmp.path().join("data/sessions").join(id).join("meta.json");
    let mut meta: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    let dto = meta["dto"].as_object_mut().context("Session metadata")?;
    dto.remove("branch");
    dto.remove("project");
    let legacy = serde_json::to_vec(&meta)?;
    std::fs::write(&path, &legacy)?;

    let daemon = SessionTestHarness::start_in(tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let list = send_rpc(
        &mut ws,
        2,
        "session.list",
        Some(json!(zaino_protocol::SessionListParams::all())),
    )
    .await?;
    assert_eq!(list["result"]["sessions"][0]["project"], "repo");
    assert_eq!(std::fs::read(path)?, legacy);
    daemon.handle.shutdown().await;
    Ok(())
}

/// A managed worktree with one tracked file, made through the Daemon.
struct Managed {
    harness: SessionTestHarness,
    ws: WsClient,
    source: std::path::PathBuf,
    id: String,
    checkout: std::path::PathBuf,
    next_request: i64,
}

impl Managed {
    async fn create() -> anyhow::Result<Self> {
        let harness = SessionTestHarness::start().await?;
        let source = harness.tmp.path().join("repo");
        init_git_repo(&source)?;
        std::fs::write(source.join("tracked"), "tracked\n")?;
        git(&source, &["add", "tracked"])?;
        commit(&source)?;
        let mut ws = harness.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let added = send_rpc(
            &mut ws,
            2,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": source})),
        )
        .await?;
        send_rpc(
            &mut ws,
            3,
            "workspace.create_worktree",
            Some(json!({
                "workspace_id": added["result"]["workspace"]["id"],
                "branch": "feature/kept", "new_branch": true,
            })),
        )
        .await?;
        let changed = notification(&mut ws, "workspace.changed").await?;
        let id = changed["workspace"]["id"]
            .as_str()
            .context("worktree id")?
            .to_owned();
        let checkout = std::path::PathBuf::from(
            changed["workspace"]["path"]
                .as_str()
                .context("worktree path")?,
        );
        Ok(Self {
            harness,
            ws,
            source,
            id,
            checkout,
            next_request: 10,
        })
    }

    /// Restarts the Daemon after `edit` changed its persisted Workspace registry.
    async fn restart(mut self, edit: impl FnOnce(&mut Value, &str)) -> anyhow::Result<Self> {
        let path = self.harness.tmp.path().join("data/workspaces.json");
        let tmp = self.harness.tmp;
        self.harness.handle.shutdown().await;
        let mut registry: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        edit(&mut registry, &self.id);
        std::fs::write(&path, serde_json::to_vec_pretty(&registry)?)?;
        self.harness = SessionTestHarness::start_in(tmp, false).await?;
        self.ws = self.harness.connect().await?;
        initialize_v3(&mut self.ws, 1).await?;
        Ok(self)
    }

    async fn archive(&mut self, force: bool) -> anyhow::Result<Value> {
        self.next_request += 1;
        send_rpc(
            &mut self.ws,
            self.next_request,
            "workspace.archive",
            Some(json!({"workspace_id": self.id, "force": force})),
        )
        .await
    }

    fn staged(&self) -> std::path::PathBuf {
        self.checkout.with_file_name("removing")
    }

    fn git_lists_checkout(&self) -> anyhow::Result<bool> {
        let output = std::process::Command::new("git")
            .current_dir(&self.source)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output()?;
        anyhow::ensure!(output.status.success(), "git worktree list failed");
        Ok(String::from_utf8(output.stdout)?.split('\0').any(|line| {
            line.strip_prefix("worktree ")
                .is_some_and(|entry| Path::new(entry) == self.checkout)
        }))
    }

    async fn assert_archived(mut self) -> anyhow::Result<()> {
        assert!(!self.checkout.exists());
        assert!(!self.staged().exists());
        assert!(!self.checkout.parent().context("slot")?.exists());
        assert!(!self.git_lists_checkout()?);
        git(
            &self.source,
            &["show-ref", "--verify", "refs/heads/feature/kept"],
        )?;
        let listed = send_rpc(&mut self.ws, 900, METHOD_WORKSPACE_LIST, None).await?;
        let listed = listed["result"]["workspaces"]
            .as_array()
            .context("workspaces")?;
        assert_eq!(listed.len(), 1, "{listed:?}");
        let registry = read_workspace_registry(&self.harness)?;
        assert!(registry.get("removing_worktrees").is_none(), "{registry}");
        self.harness.handle.shutdown().await;
        Ok(())
    }
}

fn error_text(response: &Value) -> &str {
    response["error"]["message"].as_str().unwrap_or_default()
}

fn mark_removing(registry: &mut Value, id: &str) {
    registry["removing_worktrees"] = json!([id]);
}

/// A read-only slot makes the rename fail, as an open file does on Windows.
#[cfg(unix)]
#[tokio::test]
async fn archive_whose_rename_fails_deletes_nothing_and_finishes_later() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut managed = Managed::create().await?;
    let slot = managed.checkout.parent().context("slot")?.to_owned();
    std::fs::write(managed.checkout.join("untracked"), "untracked")?;
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o500))?;
    let failed = managed.archive(true).await;
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700))?;
    let failed = failed?;

    let message = error_text(&failed);
    assert!(message.contains("Sessions archived"), "{failed}");
    assert!(message.contains("Nothing was deleted"), "{failed}");
    assert!(
        message.contains(managed.checkout.to_str().context("UTF-8")?),
        "{failed}"
    );
    assert!(managed.checkout.join(".git").is_file());
    assert!(managed.checkout.join("tracked").is_file());
    assert!(managed.checkout.join("untracked").is_file());
    assert!(managed.git_lists_checkout()?);

    let mut managed = managed.restart(|_, _| {}).await?;
    let archived = managed.archive(true).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[cfg(windows)]
#[tokio::test]
async fn archive_with_an_open_file_deletes_nothing_and_finishes_later() -> anyhow::Result<()> {
    use std::os::windows::fs::OpenOptionsExt as _;

    let mut managed = Managed::create().await?;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(managed.checkout.join("tracked"))?;
    let failed = managed.archive(true).await?;
    assert!(
        error_text(&failed).contains("Nothing was deleted"),
        "{failed}"
    );
    assert!(managed.checkout.join(".git").is_file());
    assert!(managed.git_lists_checkout()?);
    drop(held);
    let archived = managed.archive(true).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

/// The Daemon stopped after the rename: Git still lists the worktree, so
/// nothing is deleted yet and every check of the archive applies again.
#[tokio::test]
async fn archive_interrupted_after_the_rename_checks_the_worktree_again() -> anyhow::Result<()> {
    let managed = Managed::create().await?;
    std::fs::write(managed.checkout.join("untracked"), "untracked")?;
    rename_dir_for_test(&managed.checkout, &managed.staged()).await?;
    let mut managed = managed.restart(mark_removing).await?;
    let refused = managed.archive(false).await?;
    assert!(
        error_text(&refused).contains("uncommitted changes; confirmation required"),
        "{refused}"
    );
    assert!(managed.checkout.join("untracked").is_file());
    let archived = managed.archive(true).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
async fn archive_interrupted_while_deleting_finishes() -> anyhow::Result<()> {
    let managed = Managed::create().await?;
    rename_dir_for_test(&managed.checkout, &managed.staged()).await?;
    git(&managed.source, &["worktree", "prune", "--expire", "now"])?;
    std::fs::remove_file(managed.staged().join(".git"))?;
    let mut managed = managed.restart(mark_removing).await?;
    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
async fn archive_interrupted_before_the_rename_or_after_the_delete_finishes() -> anyhow::Result<()>
{
    let mut managed = Managed::create().await?.restart(mark_removing).await?;
    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await?;

    let managed = Managed::create().await?;
    std::fs::remove_dir_all(&managed.checkout)?;
    git(&managed.source, &["worktree", "prune", "--expire", "now"])?;
    let mut managed = managed.restart(mark_removing).await?;
    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

/// `git worktree remove` stopped on an open file: `.git` and the Git entry are gone.
#[tokio::test]
async fn archive_of_a_worktree_without_git_data_needs_confirmation() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    std::fs::remove_file(managed.checkout.join(".git"))?;
    git(&managed.source, &["worktree", "prune", "--expire", "now"])?;
    let outside = managed.harness.tmp.path().join("outside");
    std::fs::create_dir(&outside)?;
    std::fs::write(outside.join("keep"), "keep")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, managed.checkout.join("link"))?;
    #[cfg(windows)]
    anyhow::ensure!(
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(managed.checkout.join("link"))
            .arg(&outside)
            .status()?
            .success(),
        "mklink failed"
    );

    let refused = managed.archive(false).await?;
    assert!(
        error_text(&refused).contains("Git data is missing"),
        "{refused}"
    );
    assert!(
        error_text(&refused).contains("confirmation required"),
        "{refused}"
    );
    assert!(managed.checkout.join("tracked").is_file());
    let archived = managed.archive(true).await?;
    assert!(archived["error"].is_null(), "{archived}");
    assert_eq!(std::fs::read_to_string(outside.join("keep"))?, "keep");
    managed.assert_archived().await
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a worktree slot behind a link"
)]
async fn archive_refuses_a_folder_without_git_data_behind_a_link() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    std::fs::remove_file(managed.checkout.join(".git"))?;
    git(&managed.source, &["worktree", "prune", "--expire", "now"])?;
    let slot = managed.checkout.parent().context("slot")?.to_owned();
    let moved = managed.harness.tmp.path().join("moved");
    std::fs::rename(&slot, &moved)?;
    std::os::unix::fs::symlink(&moved, &slot)?;
    let refused = managed.archive(true).await?;
    assert!(
        error_text(&refused).contains("path has changed"),
        "{refused}"
    );
    assert!(moved.join("checkout/tracked").is_file());
    managed.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn archive_refuses_a_folder_without_git_data_that_holds_another_worktree()
-> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    std::fs::remove_file(managed.checkout.join(".git"))?;
    git(&managed.source, &["worktree", "prune", "--expire", "now"])?;
    let inner = managed.checkout.join("inner");
    git(
        &managed.source,
        &[
            "worktree",
            "add",
            "-b",
            "inner",
            inner.to_str().context("UTF-8")?,
        ],
    )?;
    let refused = managed.archive(true).await?;
    assert!(
        error_text(&refused).contains("Git lists another worktree"),
        "{refused}"
    );
    assert!(inner.join("tracked").is_file());
    assert!(managed.checkout.join("tracked").is_file());
    managed.harness.handle.shutdown().await;
    Ok(())
}

async fn register_inner(managed: &mut Managed, path: &Path) -> anyhow::Result<()> {
    init_git_repo(path)?;
    std::fs::write(path.join("draft"), "keep")?;
    let added = send_rpc(
        &mut managed.ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": path})),
    )
    .await?;
    assert_eq!(added["result"]["workspace"]["name"], "inner", "{added}");
    Ok(())
}

async fn assert_inner_protected(mut managed: Managed, root: &Path) -> anyhow::Result<()> {
    let registry = managed.harness.tmp.path().join("data/workspaces.json");
    let before = std::fs::read(&registry)?;
    for force in [false, true] {
        let refused = managed.archive(force).await?;
        assert!(
            error_text(&refused).contains("Workspace inner"),
            "{refused}"
        );
        assert_eq!(std::fs::read(&registry)?, before);
        assert!(managed.git_lists_checkout()?);
        assert!(root.join("tracked").is_file());
        assert!(root.join("inner/.git").is_dir());
        assert_eq!(std::fs::read_to_string(root.join("inner/draft"))?, "keep");
    }
    managed.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn archive_refuses_an_ignored_registered_repository() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    let root = managed.checkout.clone();
    std::fs::write(root.join(".gitignore"), "inner/\n")?;
    git(&root, &["add", ".gitignore"])?;
    commit(&root)?;
    register_inner(&mut managed, &root.join("inner")).await?;
    git(&root, &["check-ignore", "inner/draft"])?;
    assert_inner_protected(managed, &root).await
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Replace a registered directory with a symlink after registration"
)]
async fn archive_refuses_a_registered_alias_into_the_checkout() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    let root = managed.checkout.clone();
    let alias = managed.harness.tmp.path().join("inner");
    register_inner(&mut managed, &alias).await?;
    let inner = root.join("inner");
    std::fs::rename(&alias, &inner)?;
    std::os::unix::fs::symlink(&inner, &alias)?;
    assert_inner_protected(managed, &root).await
}

#[tokio::test]
async fn archive_refuses_a_registered_repository_in_staged_files() -> anyhow::Result<()> {
    let managed = Managed::create().await?;
    let staged = managed.staged();
    rename_dir_for_test(&managed.checkout, &staged).await?;
    let mut managed = managed.restart(mark_removing).await?;
    register_inner(&mut managed, &staged.join("inner")).await?;
    assert_inner_protected(managed, &staged).await
}

#[tokio::test]
async fn archive_refuses_a_checkout_that_holds_an_ignored_nested_worktree() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    std::fs::write(managed.checkout.join(".gitignore"), ".worktrees/\n")?;
    git(&managed.checkout, &["add", ".gitignore"])?;
    commit(&managed.checkout)?;

    let inner = managed.checkout.join(".worktrees/b");
    git(
        &managed.checkout,
        &[
            "worktree",
            "add",
            "-b",
            "nested-ignored",
            inner.to_str().context("UTF-8")?,
        ],
    )?;
    let draft = inner.join("draft.txt");
    std::fs::write(&draft, "uncommitted nested work\n")?;

    let status = std::process::Command::new("git")
        .current_dir(&managed.checkout)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()?;
    anyhow::ensure!(status.status.success(), "git status failed");
    assert!(
        status.stdout.is_empty(),
        "outer checkout must be clean: {}",
        String::from_utf8_lossy(&status.stdout)
    );

    for force in [false, true] {
        let refused = managed.archive(force).await?;
        assert!(
            error_text(&refused).contains("Git lists another worktree"),
            "force={force}: {refused}"
        );
        assert!(
            error_text(&refused).contains("nothing was deleted"),
            "force={force}: {refused}"
        );
        assert_eq!(
            std::fs::read_to_string(&draft)?,
            "uncommitted nested work\n",
            "force={force}: nested draft must stay on disk"
        );
        assert!(
            inner.join("tracked").is_file(),
            "force={force}: nested checkout must stay on disk"
        );
        assert!(
            managed.checkout.join("tracked").is_file(),
            "force={force}: outer checkout must stay on disk"
        );
        assert!(
            managed.git_lists_checkout()?,
            "force={force}: Git must still list the outer checkout"
        );
    }

    managed.harness.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn archive_whose_delete_stops_part_way_names_the_rest_and_finishes_later()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut managed = Managed::create().await?;
    let sealed = managed.checkout.join("sealed");
    std::fs::create_dir(&sealed)?;
    std::fs::write(sealed.join("file"), "sealed")?;
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o500))?;
    let failed = managed.archive(true).await;
    let staged = managed.staged();
    std::fs::set_permissions(
        staged.join("sealed"),
        std::fs::Permissions::from_mode(0o700),
    )?;
    let failed = failed?;

    assert!(
        error_text(&failed).contains("Sessions archived"),
        "{failed}"
    );
    assert!(
        error_text(&failed).contains(staged.to_str().context("UTF-8")?),
        "{failed}"
    );
    assert!(staged.join("sealed/file").is_file());
    assert!(!managed.git_lists_checkout()?);

    let mut managed = managed.restart(|_, _| {}).await?;
    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

/// Reads the Workspace list until the entry has this `missing` state.
async fn wait_for_missing(ws: &mut WsClient, missing: bool) -> anyhow::Result<()> {
    // The ticket allows 5 s. The request ID is new for each read.
    tokio::time::timeout(Duration::from_secs(5), async {
        for request in 1000.. {
            let listed = send_rpc(ws, request, METHOD_WORKSPACE_LIST, None).await?;
            let entry = &listed["result"]["workspaces"][0];
            if entry["missing"].as_bool().unwrap_or(false) == missing {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("out of request IDs")
    })
    .await
    .map_err(|_| anyhow::anyhow!("missing = {missing} did not appear"))?
}

#[expect(
    clippy::disallowed_methods,
    reason = "Integration test renames the Workspace folder"
)]
#[cfg_attr(
    not(windows),
    expect(
        clippy::unused_async,
        reason = "Windows retries asynchronously with tokio::time::sleep"
    )
)]
async fn rename_dir_for_test(from: &Path, to: &Path) -> anyhow::Result<()> {
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        // On Windows, head_watcher polls Git on a short timer in this test, and
        // Windows refuses to rename a directory while a child git.exe uses it as CWD
        // (os error 32) or a transient handle denies access (os error 5).
        let mut remaining = Duration::from_secs(2);
        let mut delay = Duration::from_millis(25);
        loop {
            match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(error)
                    if matches!(error.raw_os_error(), Some(5 | 32 | 33))
                        && !remaining.is_zero() =>
                {
                    let wait = delay.min(remaining);
                    tokio::time::sleep(wait).await;
                    remaining = remaining.saturating_sub(wait);
                    delay = (delay * 2).min(Duration::from_millis(100));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

#[tokio::test]
async fn a_renamed_folder_is_missing_until_it_is_back() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start_with_head_intervals(
        Duration::from_millis(150),
        Duration::from_millis(200),
    )
    .await?;
    register_fake_harness(&harness.handle, "slow_reply", None, vec![]);
    let root = dunce::canonicalize(harness.tmp.path())?;
    let repo = root.join("repo");
    let moved = root.join("renamed");
    init_git_repo(&repo)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let id = added["result"]["workspace"]["id"].clone();
    let create = json!({"workspace_id": id, "harness": "fake"});
    let session = send_rpc(&mut ws, 3, "session.create", Some(create.clone())).await?;
    let session_id = session["result"]["session"]["id"].clone();
    assert!(session_id.is_string(), "{session}");
    let registry = harness.tmp.path().join("data/workspaces.json");
    let registered = std::fs::read(&registry)?;

    // End the fake agent through Daemon shutdown so no process holds the folder as its
    // working directory: Windows refuses to rename a folder that is an open process CWD.
    drop(ws);
    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "slow_reply", None, vec![]);
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    rename_dir_for_test(&repo, &moved).await?;
    wait_for_missing(&mut ws, true).await?;

    let refused = send_rpc(&mut ws, 4, "session.create", Some(create.clone())).await?;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert_eq!(message, format!("Folder not found: {}", repo.display()));
    let prompt = json!({"session_id": session_id, "text": "hello"});
    let refused = send_rpc(&mut ws, 5, "session.prompt", Some(prompt)).await?;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert_eq!(message, format!("Folder not found: {}", repo.display()));
    let listed = send_rpc(&mut ws, 6, "session.list", Some(json!({}))).await?;
    assert_eq!(listed["result"]["sessions"][0]["id"], session_id);
    assert_eq!(listed["result"]["sessions"][0]["archived"], false);
    assert_eq!(std::fs::read(&registry)?, registered, "nothing changes");
    assert!(!repo.exists());

    rename_dir_for_test(&moved, &repo).await?;
    wait_for_missing(&mut ws, false).await?;

    // A new Client learns the state at once.
    ws.close(None).await?;
    while ws.next().await.is_some() {}
    rename_dir_for_test(&repo, &moved).await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    tokio::time::timeout(Duration::from_secs(1), wait_for_missing(&mut ws, true)).await??;
    rename_dir_for_test(&moved, &repo).await?;
    wait_for_missing(&mut ws, false).await?;

    // Another repository at the same path is not the registered one.
    rename_dir_for_test(&repo, &moved).await?;
    init_git_repo(&repo)?;
    std::fs::remove_dir_all(repo.join(".git"))?;
    let elsewhere = root.join("elsewhere.git");
    git(
        &repo,
        &[
            "init",
            "--quiet",
            "--separate-git-dir",
            &elsewhere.display().to_string(),
        ],
    )?;
    wait_for_missing(&mut ws, true).await?;
    let refused = send_rpc(&mut ws, 7, "session.create", Some(create)).await?;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains(&repo.display().to_string()), "{refused}");
    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test replaces the repository Git directory"
)]
async fn a_replaced_git_directory_is_watched_again() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start_with_head_intervals(
        Duration::from_millis(150),
        Duration::from_millis(200),
    )
    .await?;
    let repo = dunce::canonicalize(harness.tmp.path())?.join("repo");
    init_git_repo(&repo)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    // The first folder check records the directory that is there now.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The same repository in a new directory, for example from a backup.
    let copied = Command::new("cp")
        .current_dir(&repo)
        .args(["-R", ".git", ".git.new"])
        .status()?;
    anyhow::ensure!(copied.success(), "cp failed");
    std::fs::rename(repo.join(".git"), repo.join(".git.old"))?;
    std::fs::rename(repo.join(".git.new"), repo.join(".git"))?;
    // 5x the 200 ms folder check interval so the replaced .git directory is re-watched.
    tokio::time::sleep(Duration::from_millis(1000)).await;

    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/other"])?;
    tokio::time::timeout(Duration::from_secs(5), async {
        for request in 1000.. {
            let listed = send_rpc(&mut ws, request, METHOD_WORKSPACE_LIST, None).await?;
            if listed["result"]["workspaces"][0]["branch"] == "other" {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("out of request IDs")
    })
    .await?
}

#[tokio::test]
async fn archive_honors_info_exclude_but_no_other_repository_ignore_setting() -> anyhow::Result<()>
{
    let mut managed = Managed::create().await?;
    let info = managed.source.join(".git/info");
    std::fs::create_dir_all(&info)?;
    std::fs::write(info.join("exclude"), "local-only\n")?;
    let excludes = managed.harness.tmp.path().join("excludes");
    std::fs::write(&excludes, "config-only\n")?;
    git(
        &managed.source,
        &["config", "core.excludesFile", &shell_path(&excludes)],
    )?;
    std::fs::write(managed.checkout.join("local-only"), "ignored")?;
    let config_only = managed.checkout.join("config-only");
    std::fs::write(&config_only, "not ignored by Zaino")?;

    let refused = managed.archive(false).await?;
    assert!(
        error_text(&refused).contains("uncommitted changes"),
        "{refused}"
    );

    std::fs::remove_file(config_only)?;
    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
async fn archive_ignores_an_oversized_info_exclude() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    let info = managed.source.join(".git/info");
    std::fs::create_dir_all(&info)?;
    let rules = format!("local-only\n{}", "#\n".repeat(1024 * 1024));
    std::fs::write(info.join("exclude"), rules)?;
    std::fs::write(managed.checkout.join("local-only"), "kept")?;

    let refused = managed.archive(false).await?;
    assert!(
        error_text(&refused).contains("uncommitted changes"),
        "{refused}"
    );
    managed.harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
#[cfg(unix)]
async fn archive_does_not_block_on_a_fifo_info_exclude() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    let info = managed.source.join(".git/info");
    std::fs::create_dir_all(&info)?;
    let exclude = info.join("exclude");
    if exclude.try_exists()? {
        std::fs::remove_file(&exclude)?;
    }
    let made = std::process::Command::new("mkfifo")
        .arg(&exclude)
        .status()?;
    anyhow::ensure!(made.success(), "mkfifo failed");

    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
#[cfg(unix)]
async fn archive_requires_confirmation_for_git_warnings() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    std::os::unix::fs::symlink("missing", managed.checkout.join(".gitignore"))?;
    let tracked = managed.checkout.join("tracked");
    std::fs::write(&tracked, "draft")?;

    let refused = managed.archive(false).await?;
    assert!(error_text(&refused).contains(".gitignore"), "{refused}");
    assert!(
        error_text(&refused).contains("confirmation required"),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(tracked)?, "draft");
    let archived = managed.archive(true).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
async fn archive_accepts_sparse_omissions_but_preserves_edits() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    git(
        &managed.checkout,
        &["sparse-checkout", "set", "--no-cone", "!/tracked"],
    )?;
    let tracked = managed.checkout.join("tracked");
    assert!(!tracked.try_exists()?);
    std::fs::write(&tracked, "sparse edit")?;
    let refused = managed.archive(false).await?;
    assert!(
        error_text(&refused).contains("uncommitted changes; confirmation required"),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(&tracked)?, "sparse edit");

    std::fs::remove_file(tracked)?;
    let archived = managed.archive(false).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
async fn archive_checks_flagged_files_without_changing_the_index() -> anyhow::Result<()> {
    for flag in ["--skip-worktree", "--assume-unchanged"] {
        let mut managed = Managed::create().await?;
        git(&managed.checkout, &["update-index", flag, "tracked"])?;
        let gitdir = std::fs::read_to_string(managed.checkout.join(".git"))?;
        let admin = Path::new(gitdir.trim().strip_prefix("gitdir: ").context("gitdir")?);
        let index = admin.join("index");
        let before = std::fs::read(&index)?;
        let tracked = managed.checkout.join("tracked");
        let original = std::fs::read(&tracked)?;
        std::fs::write(&tracked, "hidden edit")?;

        let refused = managed.archive(false).await?;
        assert!(
            error_text(&refused).contains("uncommitted changes; confirmation required"),
            "{flag} {refused}"
        );
        assert_eq!(std::fs::read_to_string(&tracked)?, "hidden edit");
        assert_eq!(std::fs::read(index)?, before);

        std::fs::write(tracked, original)?;
        let archived = managed.archive(false).await?;
        assert!(archived["error"].is_null(), "{flag} {archived}");
        managed.assert_archived().await?;
    }
    Ok(())
}

#[tokio::test]
async fn client_archive_with_corrupt_index_requires_force() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    let gitdir = std::fs::read_to_string(managed.checkout.join(".git"))?;
    let admin = Path::new(gitdir.trim().strip_prefix("gitdir: ").context("gitdir")?);
    std::fs::write(admin.join("index"), "invalid")?;
    let tracked = managed.checkout.join("tracked");
    std::fs::write(&tracked, "draft")?;

    let refused = managed.archive(false).await?;
    assert!(error_text(&refused).contains("Git"), "{refused}");
    assert_eq!(std::fs::read_to_string(tracked)?, "draft");
    assert_eq!(std::fs::read_to_string(admin.join("index"))?, "invalid");

    let archived = managed.archive(true).await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}

#[tokio::test]
async fn archive_rechecks_confirmed_changes() -> anyhow::Result<()> {
    let mut managed = Managed::create().await?;
    let file = managed.checkout.join("pending");
    std::fs::write(&file, "first")?;
    let refused = managed.archive(false).await?;
    assert!(error_text(&refused).contains("confirmation required"));
    std::fs::write(&file, "later")?;
    let confirmed = |response: &Value| {
        json!({
            "workspace_id": managed.id, "force": true,
            "confirmation": response["error"]["data"]["confirmation"],
        })
    };
    let retry = send_rpc(
        &mut managed.ws,
        100,
        "workspace.archive",
        Some(confirmed(&refused)),
    )
    .await?;
    assert!(
        error_text(&retry).contains("confirmation required"),
        "{retry}"
    );
    assert_eq!(std::fs::read_to_string(file)?, "later");
    let archived = send_rpc(
        &mut managed.ws,
        101,
        "workspace.archive",
        Some(confirmed(&retry)),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    managed.assert_archived().await
}
