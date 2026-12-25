use super::*;

async fn repository(files: usize) -> anyhow::Result<(SessionTestHarness, WsClient, Value)> {
    let harness = SessionTestHarness::start().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let root = harness.tmp.path().join("repo");
    init_git_repo(&root)?;
    for i in 0..files {
        let dir = root.join(format!("src{}", i / 1000));
        if i % 1000 == 0 {
            std::fs::create_dir(&dir)?;
        }
        std::fs::write(dir.join(format!("file{i:05}.rs")), "")?;
    }
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":root}))).await?;
    let params = json!({"workspace_id":added["result"]["workspace"]["id"],"query":"file"});
    Ok((harness, ws, params))
}

#[tokio::test]
async fn leaving_workspace_releases_completion_on_a_live_socket() -> anyhow::Result<()> {
    let (_harness, mut ws, params) = repository(1).await?;
    let first = send_rpc(&mut ws, 3, "complete.paths", Some(params.clone())).await?;
    assert_eq!(first["result"]["paths"][0]["path"], "src0/file00000.rs");
    let release = json!({"workspace_id":params["workspace_id"],"query":null});
    let closed = send_rpc(&mut ws, 4, "complete.paths", Some(release)).await?;
    assert_eq!(closed["result"]["paths"], json!([]), "{closed}");
    let reopened = send_rpc(&mut ws, 5, "complete.paths", Some(params)).await?;
    assert_eq!(reopened["result"], first["result"]);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn completion_skips_leaf_symlinks() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = repository(0).await?;
    let root = harness.tmp.path().join("repo");
    std::fs::write(harness.tmp.path().join("outside.txt"), "")?;
    std::fs::write(root.join("visible.txt"), "")?;
    std::os::unix::fs::symlink("../outside.txt", root.join("leak"))?;
    std::os::unix::fs::symlink("visible.txt", root.join("alias"))?;
    params["query"] = json!("");
    let reply = send_rpc(&mut ws, 3, "complete.paths", Some(params)).await?;
    assert_eq!(
        reply["result"]["paths"],
        json!([{"path":"visible.txt","kind":"file"}]),
        "{reply}"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves the tracked folder behind a symlink"
)]
async fn completion_skips_tracked_file_below_replaced_directory() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = repository(1).await?;
    let root = harness.tmp.path().join("repo");
    let added = Command::new("git")
        .current_dir(&root)
        .args(["add", "src0/file00000.rs"])
        .output()?;
    anyhow::ensure!(added.status.success(), "git add failed");
    std::fs::rename(root.join("src0"), harness.tmp.path().join("outside"))?;
    std::os::unix::fs::symlink("../outside", root.join("src0"))?;
    params["query"] = json!("");
    let reply = send_rpc(&mut ws, 3, "complete.paths", Some(params)).await?;
    assert_eq!(reply["result"]["paths"], json!([]), "{reply}");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a folder behind a symlink"
)]
async fn prompt_rechecks_selected_path_after_symlink_swap() -> anyhow::Result<()> {
    let (harness, mut ws, params) = repository(1).await?;
    register_fake_harness(&harness.handle, "links", None, Vec::new());
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id":params["workspace_id"],"harness":"fake"
        })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("missing session")?;
    let reply = send_rpc(&mut ws, 4, "complete.paths", Some(params)).await?;
    let path = "src0/file00000.rs";
    assert_eq!(reply["result"]["paths"][0]["path"], path);
    let root = harness.tmp.path().join("repo");
    std::fs::rename(root.join("src0"), harness.tmp.path().join("outside"))?;
    std::os::unix::fs::symlink("../outside", root.join("src0"))?;
    std::os::unix::fs::symlink("../outside/file00000.rs", root.join("leak"))?;
    for selected in [path, "leak"] {
        let reply = send_rpc(
            &mut ws,
            5,
            METHOD_SESSION_PROMPT,
            Some(json!({
                "session_id":session_id,"text":selected,"paths":[{"start":0,"path":selected}]
            })),
        )
        .await?;
        assert_eq!(
            reply["error"]["code"],
            zaino_protocol::INVALID_PARAMS,
            "{reply}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn newer_query_cancels_pending_search() -> anyhow::Result<()> {
    let (_harness, mut ws, mut params) = repository(100).await?;
    for (id, query) in [(3, "file"), (4, "file00099")] {
        params["query"] = json!(query);
        ws.feed(Message::Text(
            json!({"jsonrpc":"2.0","method":"complete.paths","params":params,"id":id})
                .to_string()
                .into(),
        ))
        .await?;
    }
    ws.flush().await?;
    let mut replies = BTreeMap::new();
    while replies.len() < 2 {
        let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await?
            .context("closed")??;
        if let Message::Text(text) = msg {
            let reply: Value = serde_json::from_str(&text)?;
            if let Some(id) = reply["id"].as_i64() {
                replies.insert(id, reply);
            }
        }
    }
    assert_eq!(replies[&3]["error"]["message"], "request cancelled");
    assert_eq!(
        replies[&4]["result"]["paths"][0]["path"],
        "src0/file00099.rs"
    );
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test timing and a file rename"
)]
async fn paths_follow_workspace_changes_and_limit_matches() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = repository(60).await?;
    let reply = send_rpc(&mut ws, 3, "complete.paths", Some(params.clone())).await?;
    assert_eq!(
        reply["result"]["paths"]
            .as_array()
            .context("missing paths")?
            .len(),
        50
    );
    let root = harness.tmp.path().join("repo");
    std::fs::rename(root.join("src0/file00000.rs"), root.join("renamed.rs"))?;
    std::fs::write(root.join(".gitignore"), "src0/\n")?;
    params["query"] = json!("");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send_rpc(&mut ws, 4, "complete.paths", Some(params.clone())).await?;
        if reply["result"]["paths"]
            == json!([{"path":".gitignore","kind":"file"},{"path":"renamed.rs","kind":"file"}])
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{reply}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "#169 creates 100,000 files for the latency benchmark"]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn benchmark_complete_paths() -> anyhow::Result<()> {
    let (_harness, mut ws, mut params) = repository(100_000).await?;
    let start = std::time::Instant::now();
    let first = send_rpc(&mut ws, 3, "complete.paths", Some(params.clone())).await?;
    let cold = start.elapsed();
    assert_eq!(
        first["result"]["paths"]
            .as_array()
            .context("missing paths")?
            .len(),
        50
    );
    let mut samples = Vec::new();
    for i in 0..100 {
        params["query"] = json!(format!("file{:05}", 99999 - i));
        let start = std::time::Instant::now();
        let reply = send_rpc(&mut ws, i + 4, "complete.paths", Some(params.clone())).await?;
        samples.push(start.elapsed());
        assert_eq!(
            reply["result"]["paths"][0]["path"],
            format!("src99/file{:05}.rs", 99999 - i)
        );
    }
    samples.sort_unstable();
    eprintln!(
        "100,000 files, cold {cold:?}, 100 warm RPCs p50 {:?}, p95 {:?}, max {:?}",
        samples[49], samples[94], samples[99]
    );
    Ok(())
}

#[tokio::test]
async fn rejects_path_outside_workspace_before_starting_a_turn() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let reply = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id":"missing","text":"read ../file",
            "paths":[{"start":5,"path":"../file"}]
        })),
    )
    .await?;
    assert_eq!(reply["error"]["code"], zaino_protocol::INVALID_PARAMS);
    Ok(())
}

#[tokio::test]
async fn selected_path_falls_back_to_text_on_invalid_params() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let root = harness.tmp.path().join("repo");
    init_git_repo(&root)?;
    std::fs::write(root.join("a b.rs"), "")?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":root}))).await?;
    for scenario in ["links", "text_only"] {
        let output = harness.tmp.path().join(scenario);
        register_fake_harness(
            &harness.handle,
            scenario,
            None,
            vec!["--record-prompt".into(), output.display().to_string()],
        );
        let created = send_rpc(
            &mut ws,
            3,
            METHOD_SESSION_CREATE,
            Some(json!({
                "workspace_id":added["result"]["workspace"]["id"],"harness":"fake"
            })),
        )
        .await?;
        let reply = send_rpc(
            &mut ws,
            4,
            METHOD_SESSION_PROMPT,
            Some(json!({
                "session_id":created["result"]["session"]["id"],"text":"read a b.rs!",
                "paths":[{"start":5,"path":"a b.rs"}]
            })),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
        wait_for_event(&mut ws, |ev| ev["event"]["kind"] == "agent_message_chunk").await?;
        let params: Value = serde_json::from_slice(&std::fs::read(output)?)?;
        let blocks = &params["prompt"];
        if scenario == "links" {
            assert_eq!(blocks[1]["type"], "resource_link", "{blocks}");
            assert_eq!(blocks[1]["name"], "a b.rs");
            assert!(
                blocks[1]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.starts_with("file:///") && uri.ends_with("/a%20b.rs"))
            );
            assert_eq!(blocks[0]["text"], "read ");
            assert_eq!(blocks[2]["text"], "!");
        } else {
            assert_eq!(*blocks, json!([{"type":"text","text":"read a b.rs!"}]));
        }
    }
    Ok(())
}

#[tokio::test]
async fn complete_paths_filters_git_and_ignored_files() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let root = harness.tmp.path().join("repo");
    init_git_repo(&root)?;
    std::fs::write(root.join(".gitignore"), "*.out\n")?;
    std::fs::write(root.join("hidden.out"), "")?;
    std::fs::write(root.join("visible.rs"), "")?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":root}))).await?;
    let params = json!({"workspace_id":added["result"]["workspace"]["id"],"query":""});
    let reply = send_rpc(&mut ws, 3, "complete.paths", Some(params)).await?;
    assert_eq!(
        reply["result"]["paths"],
        json!([{"path":".gitignore","kind":"file"},{"path":"visible.rs","kind":"file"}]),
        "{reply}"
    );
    Ok(())
}

#[tokio::test]
async fn completion_skips_tracked_file_when_parent_replaced_by_file() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = repository(0).await?;
    let root = harness.tmp.path().join("repo");
    std::fs::create_dir(root.join("dir"))?;
    std::fs::write(root.join("dir/file.rs"), "")?;
    std::fs::write(root.join("visible.rs"), "")?;
    let added = Command::new("git")
        .current_dir(&root)
        .args(["add", "dir/file.rs"])
        .output()?;
    anyhow::ensure!(added.status.success(), "git add failed");
    std::fs::remove_dir_all(root.join("dir"))?;
    std::fs::write(root.join("dir"), "not a dir")?;

    params["query"] = json!("");
    let reply = send_rpc(&mut ws, 3, "complete.paths", Some(params)).await?;
    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(
        reply["result"]["paths"],
        json!([{"path":"dir","kind":"file"},{"path":"visible.rs","kind":"file"}]),
        "{reply}"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn completion_skips_unreadable_directory() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let (harness, mut ws, mut params) = repository(0).await?;
    let root = harness.tmp.path().join("repo");
    let locked = root.join("locked");
    std::fs::create_dir(&locked)?;
    std::fs::write(locked.join("secret.rs"), "")?;
    std::fs::write(root.join("visible.rs"), "")?;
    let added = Command::new("git")
        .current_dir(&root)
        .args(["add", "locked/secret.rs"])
        .output()?;
    anyhow::ensure!(added.status.success(), "git add failed");

    // Establish the recursive watch while `locked` is readable, then make it
    // unreadable before triggering a rebuild so `Index::rebuild` hits
    // `PermissionDenied` and skips the entry without breaking the index.
    params["query"] = json!("");
    let initial = send_rpc(&mut ws, 3, "complete.paths", Some(params.clone())).await?;
    assert!(initial["error"].is_null(), "{initial}");

    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
    if std::fs::read_dir(&locked).is_ok() {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
        return Ok(());
    }
    std::fs::write(root.join("visible2.rs"), "")?;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let result = loop {
        let reply = send_rpc(&mut ws, 4, "complete.paths", Some(params.clone())).await?;
        if let Some(paths) = reply["result"]["paths"].as_array()
            && paths.iter().any(|p| p["path"] == "visible2.rs")
        {
            break Ok(reply);
        }
        if std::time::Instant::now() >= deadline {
            break Err(anyhow::anyhow!(
                "timed out waiting for visible2.rs: {reply}"
            ));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
    let reply = result?;
    assert_eq!(
        reply["result"]["paths"],
        json!([
            {"path":"visible.rs","kind":"file"},
            {"path":"visible2.rs","kind":"file"}
        ]),
        "{reply}"
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn completion_watches_empty_and_ignored_only_directories() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = repository(0).await?;
    let root = harness.tmp.path().join("repo");
    std::fs::create_dir(root.join("src"))?;
    std::fs::write(root.join("src/init.rs"), "")?;
    std::fs::write(root.join(".gitignore"), "*.log\n")?;

    params["query"] = json!("");
    let initial = send_rpc(&mut ws, 3, "complete.paths", Some(params.clone())).await?;
    assert!(initial["error"].is_null(), "{initial}");

    // Create an empty directory and a directory with only ignored files,
    // then rebuild the index before adding tracked/visible files inside them.
    std::fs::create_dir(root.join("src/new"))?;
    std::fs::create_dir(root.join("logs"))?;
    std::fs::write(root.join("logs/app.log"), "ignored\n")?;
    let rebuilt = send_rpc(&mut ws, 4, "complete.paths", Some(params.clone())).await?;
    assert!(rebuilt["error"].is_null(), "{rebuilt}");

    std::fs::write(root.join("src/new/a.rs"), "")?;
    std::fs::write(root.join("logs/README.md"), "")?;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send_rpc(&mut ws, 5, "complete.paths", Some(params.clone())).await?;
        let paths = reply["result"]["paths"]
            .as_array()
            .context("missing paths")?;
        let has_a = paths.iter().any(|p| p["path"] == "src/new/a.rs");
        let has_readme = paths.iter().any(|p| p["path"] == "logs/README.md");
        if has_a && has_readme {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{reply}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn completion_rewatches_deleted_and_recreated_directory() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = repository(0).await?;
    let root = harness.tmp.path().join("repo");
    let nested = root.join("src/nested");
    std::fs::create_dir_all(&nested)?;
    std::fs::write(nested.join("init.rs"), "")?;

    params["query"] = json!("");
    let initial = send_rpc(&mut ws, 3, "complete.paths", Some(params.clone())).await?;
    assert!(initial["error"].is_null(), "{initial}");

    std::fs::remove_dir_all(&nested)?;
    std::fs::create_dir_all(&nested)?;
    std::fs::write(nested.join("x.rs"), "")?;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send_rpc(&mut ws, 4, "complete.paths", Some(params.clone())).await?;
        let paths = reply["result"]["paths"]
            .as_array()
            .context("missing paths")?;
        if paths.iter().any(|p| p["path"] == "src/nested/x.rs") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{reply}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Let any trailing inotify events from recreate/x.rs settle and clear
    // `dirty` before writing `y.rs`, so only a real re-watch can detect `y.rs`.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let settled = send_rpc(&mut ws, 5, "complete.paths", Some(params.clone())).await?;
    assert!(settled["error"].is_null(), "{settled}");

    std::fs::write(nested.join("y.rs"), "")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send_rpc(&mut ws, 6, "complete.paths", Some(params.clone())).await?;
        let paths = reply["result"]["paths"]
            .as_array()
            .context("missing paths")?;
        if paths.iter().any(|p| p["path"] == "src/nested/y.rs") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{reply}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

// Only Linux inotify opens each subdirectory and fails watch() on 0o000;
// macOS FSEvents watches the root stream without opening subdirectories.
#[cfg(target_os = "linux")]
#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn completion_degrades_on_unreadable_directory_notifies_and_refreshes_after_ttl()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let (harness, mut ws, mut params) = repository(0).await?;
    let root = harness.tmp.path().join("repo");
    let workspace_id = params["workspace_id"]
        .as_str()
        .context("missing workspace_id")?
        .to_owned();
    let locked = root.join("locked");
    let later = root.join("zzz_later");
    std::fs::create_dir(&locked)?;
    std::fs::create_dir(&later)?;
    std::fs::write(later.join("initial.rs"), "")?;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
    if std::fs::read_dir(&locked).is_ok() {
        // Running as root bypasses 0o000 permissions.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
        return Ok(());
    }

    params["query"] = json!("");
    let request = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "complete.paths",
        "params": params,
    });
    ws.send(Message::Text(request.to_string().into())).await?;

    let mut reply = None;
    let mut degraded_notif = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while reply.is_none() || degraded_notif.is_none() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            drop(std::fs::set_permissions(
                &locked,
                std::fs::Permissions::from_mode(0o755),
            ));
            anyhow::bail!(
                "timed out waiting for degraded reply/notification: reply={reply:?} notif={degraded_notif:?}"
            );
        }
        let msg = tokio::time::timeout(remaining, ws.next())
            .await?
            .context("ws stream closed")??;
        if let Message::Text(text) = msg {
            let val: Value = serde_json::from_str(&text)?;
            if val.get("id").and_then(Value::as_i64) == Some(3) {
                reply = Some(val);
            } else if val.get("method").and_then(Value::as_str)
                == Some(zaino_protocol::NOTIFY_COMPLETE_PATHS_DEGRADED)
            {
                degraded_notif = Some(val);
            }
        }
    }

    let reply = reply.context("missing reply")?;
    let degraded_notif = degraded_notif.context("missing degraded notification")?;
    assert!(reply["error"].is_null(), "{reply}");
    assert!(
        reply["result"].get("degraded").is_none(),
        "CompletePathsResult must not include a degraded wire flag: {reply}"
    );
    let paths = reply["result"]["paths"]
        .as_array()
        .context("missing paths")?;
    assert!(
        paths.iter().any(|p| p["path"] == "zzz_later/initial.rs"),
        "readable directory must still complete: {reply}"
    );
    assert_eq!(
        degraded_notif["params"]["workspace_id"],
        json!(workspace_id),
        "{degraded_notif}"
    );

    // A file written into a readable watched directory appears normally.
    std::fs::write(later.join("added.rs"), "")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send_rpc(&mut ws, 4, "complete.paths", Some(params.clone())).await?;
        let paths = reply["result"]["paths"]
            .as_array()
            .context("missing paths")?;
        if paths.iter().any(|p| p["path"] == "zzz_later/added.rs") {
            break;
        }
        if std::time::Instant::now() >= deadline {
            drop(std::fs::set_permissions(
                &locked,
                std::fs::Permissions::from_mode(0o755),
            ));
            anyhow::bail!("timed out waiting for zzz_later/added.rs: {reply}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Restore permissions so a file created inside the previously unwatched
    // directory is picked up by the degraded TTL rebuild.
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
    std::fs::write(locked.join("recovered.rs"), "")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send_rpc(&mut ws, 5, "complete.paths", Some(params.clone())).await?;
        let paths = reply["result"]["paths"]
            .as_array()
            .context("missing paths")?;
        if paths.iter().any(|p| p["path"] == "locked/recovered.rs") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{reply}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}
