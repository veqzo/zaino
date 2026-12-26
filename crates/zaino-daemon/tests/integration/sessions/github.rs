use super::*;
use std::io::{Read as _, Seek as _};
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const SECRET: &str = "synthetic-ticket-reader-secret";

struct Fixture {
    daemon: SessionTestHarness,
    api: SocketAddr,
    server: tokio::task::JoinHandle<anyhow::Result<Vec<String>>>,
    ws: WsClient,
    workspace: Value,
}

impl Fixture {
    async fn new(script: Option<&str>, replies: Vec<(u16, Value)>) -> anyhow::Result<Self> {
        Self::new_with_timers(script, replies, None, None).await
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "Integration test HTTP fixture and timing"
    )]
    async fn new_with_timers(
        script: Option<&str>,
        replies: Vec<(u16, Value)>,
        merge_ms: Option<u64>,
        timer_ms: Option<u64>,
    ) -> anyhow::Result<Self> {
        let tmp = TempDir::new()?;
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin)?;
        if let Some(script) = script {
            let path = bin.join("gh");
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\n[ \"$*\" = 'auth token --hostname github.example.com' ] || exit 1\necho call >> \"$0.calls\"\n{script}\n"
                ),
            )?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let api = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            let mut last = std::time::Instant::now();
            for (status, body) in replies {
                let (s, _) = listener.accept().await?;
                let mut s = BufReader::new(s);
                let request = read_request(&mut s).await?;
                if let Some(ms) = body.get("_after_ms").and_then(Value::as_u64) {
                    assert!(last.elapsed() >= Duration::from_millis(ms));
                }
                last = std::time::Instant::now();
                requests.push(
                    request
                        .lines()
                        .next()
                        .context("missing request line")?
                        .to_owned(),
                );
                assert!(request.starts_with("GET /repos/a/b/issues/"));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains(&format!("authorization: bearer {SECRET}"))
                );
                let reset = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_secs()
                    + 3;
                let headers = body
                    .get("_headers")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .replace("RESET", &reset.to_string());
                if status == 304 {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("if-none-match: \"v1\"")
                    );
                }
                let body = body
                    .to_string()
                    .replace("API_BASE", &format!("http://{api}"));
                let response = format!(
                    "HTTP/1.1 {status} Response\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(response.as_bytes()).await?;
            }
            Ok(requests)
        });
        let daemon =
            SessionTestHarness::start_with_github_timers(tmp, true, Some(api), merge_ms, timer_ms)
                .await?;
        register_fake_harness(&daemon.handle, "echo", None, vec![]);
        let repo = daemon.tmp.path().join("repo");
        init_git_repo(&repo)?;
        for args in [
            vec!["remote", "add", "origin", "https://github.example.com/a/b"],
            vec!["symbolic-ref", "HEAD", "refs/heads/fix/42-reader"],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&repo)
                    .args(args)
                    .status()?
                    .success()
            );
        }
        let mut ws = daemon.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
        Ok(Self {
            daemon,
            server,
            ws,
            api,
            workspace: added["result"]["workspace"]["id"].clone(),
        })
    }

    async fn finish(self) -> anyhow::Result<Vec<String>> {
        drop(self.ws);
        self.daemon.handle.shutdown().await;
        tokio::time::timeout(Duration::from_secs(3), self.server).await??
    }

    async fn bind(&mut self) -> anyhow::Result<Value> {
        let reply = send_rpc(
            &mut self.ws,
            3,
            METHOD_SESSION_CREATE,
            Some(json!({"workspace_id":self.workspace,"harness":"fake"})),
        )
        .await?;
        Ok(reply["result"]["session"]["id"]
            .as_str()
            .context("missing session")?
            .into())
    }

    async fn progress(&mut self, id: &Value, field: &str) -> anyhow::Result<Value> {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let reply = send_rpc(
                    &mut self.ws,
                    4,
                    METHOD_SESSION_GET,
                    Some(json!({"session_id":id})),
                )
                .await?;
                assert!(!reply.to_string().contains(SECRET));
                let progress = &reply["result"]["session"]["progress"];
                if !progress[field].is_null() {
                    return Ok(progress.clone());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?
    }
}

fn token() -> String {
    format!("echo {SECRET}")
}

#[tokio::test]
async fn github_off_keeps_step() -> anyhow::Result<()> {
    let mut f = Fixture::new(Some(&token()), vec![(200, spec())]).await?;
    let path = f.daemon.tmp.path().join("updates.json");
    std::fs::write(
        &path,
        serde_json::to_vec(
            &json!([{"sessionUpdate":"plan_update","plan":{"type":"items","planId":"plan","entries":[{"content":"Build","status":"in_progress","priority":"medium"}]}}]),
        )?,
    )?;
    register_fake_harness(
        &f.daemon.handle,
        "echo",
        None,
        vec!["--turn-updates".into(), path.display().to_string()],
    );
    let local = f.daemon.tmp.path().join("config/daemon.toml");
    let original = format!("{}\n[foreign]\nkey = 1\n", std::fs::read_to_string(&local)?);
    std::fs::write(&local, &original)?;
    let prefs = f.daemon.tmp.path().join("config/preferences.json");
    std::fs::write(&prefs, r#"{"foreign":{"key":1}}"#)?;
    let before = send_rpc(&mut f.ws, 10, "settings.get", None).await?;
    assert_eq!(before["result"]["show_github_tickets"], true);
    let update = send_rpc(
        &mut f.ws,
        11,
        "settings.update",
        Some(json!({"show_github_tickets":false})),
    )
    .await?;
    assert_eq!(update["result"]["show_github_tickets"], false);
    let after = send_rpc(&mut f.ws, 12, "settings.get", None).await?;
    assert_eq!(after["result"]["show_github_tickets"], false);
    assert_eq!(std::fs::read_to_string(local)?, original);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(prefs)?)?["foreign"]["key"],
        1
    );
    let id = f.bind().await?;
    prompt_writes(&mut f, &id).await?;
    assert_eq!(f.progress(&id, "step").await?["step"]["text"], "Build");
    let refresh = send_rpc(
        &mut f.ws,
        13,
        "session.progress.refresh",
        Some(json!({"session_id":id})),
    )
    .await?;
    assert_eq!(refresh["result"]["progress"]["step"]["text"], "Build");
    assert!(!f.server.is_finished());
    let enabled = send_rpc(
        &mut f.ws,
        14,
        "settings.update",
        Some(json!({"show_github_tickets":true})),
    )
    .await?;
    assert_eq!(enabled["result"]["show_github_tickets"], true);
    f.progress(&id, "ticket").await?;
    assert_eq!(f.finish().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn closed_ticket_reports_parent_spec() -> anyhow::Result<()> {
    let issue =
        json!({"title":"Reader","state":"closed","parent_issue_url":"API_BASE/repos/a/b/issues/1"});
    let parent =
        json!({"title":"Progress","state":"open","sub_issues_summary":{"completed":3,"total":7}});
    let mut f = Fixture::new(Some(&token()), vec![(200, issue), (200, parent)]).await?;
    let id = f.bind().await?;
    let p = f.progress(&id, "ticket").await?;
    assert_eq!(p["binding"]["number"], 42);
    assert_eq!(
        p["ticket"],
        json!({"state":"closed","title":"Reader","spec":{"number":1,"title":"Progress","closed":3,"total":7}})
    );
    assert!(p["last_updated_ms"].is_u64());
    assert_eq!(
        f.finish().await?.as_slice(),
        [
            "GET /repos/a/b/issues/42 HTTP/1.1",
            "GET /repos/a/b/issues/1 HTTP/1.1"
        ]
    );
    Ok(())
}

async fn failure(
    script: Option<&str>,
    replies: Vec<(u16, Value)>,
    reason: &str,
    calls: usize,
) -> anyhow::Result<()> {
    let mut f = Fixture::new(script, replies).await?;
    let id = f.bind().await?;
    let p = f.progress(&id, "error_reason").await?;
    assert_eq!(p["error_reason"], reason);
    assert_eq!(p["binding"]["number"], 42);
    assert!(p["ticket"].is_null());
    let path = f.daemon.tmp.path().join("bin/gh.calls");
    assert_eq!(
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .count(),
        calls
    );
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn missing_gh() -> anyhow::Result<()> {
    failure(None, vec![], "gh_missing", 0).await
}

#[tokio::test]
async fn signed_out() -> anyhow::Result<()> {
    failure(
        Some(&format!("echo {SECRET} >&2; exit 1")),
        vec![],
        "gh_not_signed_in",
        1,
    )
    .await
}

#[tokio::test]
async fn second_unauthorized_rejects_credential() -> anyhow::Result<()> {
    failure(
        Some(&token()),
        vec![(401, json!(SECRET)); 2],
        "credential_rejected",
        2,
    )
    .await
}

#[tokio::test]
async fn rate_limited() -> anyhow::Result<()> {
    failure(
        Some(&token()),
        vec![(429, json!(SECRET))],
        "rate_limited",
        1,
    )
    .await
}

#[tokio::test]
async fn not_found_keeps_binding() -> anyhow::Result<()> {
    failure(Some(&token()), vec![(404, json!(SECRET))], "not_found", 1).await
}

fn spec() -> Value {
    json!({"title":"Roadmap","state":"open","sub_issues_summary":{"completed":2,"total":8}})
}

#[tokio::test]
async fn shared_binding_keeps_stale_spec_then_clears_on_not_found() -> anyhow::Result<()> {
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![(200, spec()), (502, json!(SECRET)), (404, json!({}))],
        Some(200),
        None,
    )
    .await?;
    let first = f.bind().await?;
    let initial = f.progress(&first, "ticket").await?;
    assert_eq!(initial["ticket"]["counts"], json!({"closed":2,"total":8}));
    let second = f.bind().await?;
    let stale = f.progress(&second, "error_reason").await?;
    assert_eq!(stale["error_reason"], "network");
    assert_eq!(stale["stale"], true);
    assert_eq!(stale["ticket"], initial["ticket"]);
    assert_eq!(stale["last_updated_ms"], initial["last_updated_ms"]);
    assert_eq!(
        f.progress(&first, "error_reason").await?["ticket"],
        stale["ticket"]
    );
    let third = f.bind().await?;
    assert_eq!(
        f.progress(&third, "error_reason").await?["error_reason"],
        "not_found"
    );
    assert!(f.progress(&first, "error_reason").await?["ticket"].is_null());
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn restart_refreshes_shared_binding_once() -> anyhow::Result<()> {
    let mut f =
        Fixture::new_with_timers(Some(&token()), vec![(200, spec()); 3], Some(200), None).await?;
    let first = f.bind().await?;
    f.progress(&first, "ticket").await?;
    let second = f.bind().await?;
    f.progress(&second, "ticket").await?;
    drop(f.ws);
    f.daemon.handle.shutdown().await;
    f.daemon = SessionTestHarness::start_with_github_timers(
        f.daemon.tmp,
        false,
        Some(f.api),
        Some(200),
        None,
    )
    .await?;
    f.ws = f.daemon.connect().await?;
    initialize_v3(&mut f.ws, 1).await?;
    for id in [first, second] {
        assert_eq!(
            f.progress(&id, "ticket").await?["ticket"]["title"],
            "Roadmap"
        );
    }
    assert_eq!(f.finish().await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn token_absent_from_trace_and_replay_after_retry() -> anyhow::Result<()> {
    let capture = tempfile::tempfile()?;
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(std::sync::Mutex::new(capture.try_clone()?))
        .finish();
    let _capture_guard = tracing::subscriber::set_default(subscriber);
    tracing::info!("capture enabled");
    let mut f = Fixture::new(Some(&token()), vec![(401, json!(SECRET)), (200, spec())]).await?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    let replay = send_rpc(
        &mut f.ws,
        5,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id})),
    )
    .await?;
    assert!(!replay.to_string().contains(SECRET));
    assert_eq!(
        std::fs::read_to_string(f.daemon.tmp.path().join("bin/gh.calls"))?
            .lines()
            .count(),
        2
    );
    let mut capture = capture;
    capture.rewind()?;
    let mut log = String::new();
    capture.read_to_string(&mut log)?;
    assert!(log.contains("capture enabled"));
    assert!(!log.contains(SECRET));
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn successful_response_cannot_echo_token_into_progress() -> anyhow::Result<()> {
    failure(
        Some(&token()),
        vec![(
            200,
            json!({"title":format!("rejected {SECRET}"),"state":"open"}),
        )],
        "network",
        1,
    )
    .await
}

#[tokio::test]
async fn refuses_parent_outside_api_base() -> anyhow::Result<()> {
    let body = json!({"title":"Ticket","state":"open","parent_issue_url":"https://elsewhere.invalid/repos/a/b/issues/1"});
    failure(Some(&token()), vec![(200, body)], "network", 1).await
}

#[tokio::test]
async fn shutdown_reaps_gh() -> anyhow::Result<()> {
    let mut f = Fixture::new(Some("echo $$ > \"$0.pid\"; exec /bin/sleep 120"), vec![]).await?;
    f.bind().await?;
    let path = f.daemon.tmp.path().join("bin/gh.pid");
    let pid = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(raw) = std::fs::read_to_string(&path)
                && let Ok(pid) = raw.trim().parse::<i32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    tokio::time::timeout(Duration::from_secs(3), f.finish()).await??;
    assert_eq!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    );
    Ok(())
}

#[tokio::test]
async fn archived_last_binding_drops_cached_ticket() -> anyhow::Result<()> {
    let mut f = Fixture::new(Some(&token()), vec![(200, spec()), (503, json!({}))]).await?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    let archived = send_rpc(
        &mut f.ws,
        5,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id":id})),
    )
    .await?;
    assert!(archived["error"].is_null());
    let new_id = f.bind().await?;
    let p = f.progress(&new_id, "error_reason").await?;
    assert_eq!(p["error_reason"], "network");
    assert!(p["ticket"].is_null());
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn manual_refresh_uses_cached_etag_below_budget_floor() -> anyhow::Result<()> {
    let mut initial = spec();
    initial["_headers"] =
        json!("ETag: \"v1\"\r\nx-ratelimit-remaining: 1\r\nx-ratelimit-reset: 4102444800\r\n");
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![(200, initial), (304, json!(null))],
        Some(200),
        None,
    )
    .await?;
    let id = f.bind().await?;
    let old = f.progress(&id, "ticket").await?;
    let result = send_rpc(
        &mut f.ws,
        5,
        "session.progress.refresh",
        Some(json!({"session_id":id})),
    )
    .await?;
    assert_eq!(result["result"]["progress"]["ticket"], old["ticket"]);
    assert!(result["result"]["progress"]["error_reason"].is_null());
    assert_eq!(f.finish().await?.len(), 2);
    Ok(())
}

async fn prompt_writes(f: &mut Fixture, id: &Value) -> anyhow::Result<()> {
    let reply = send_rpc(
        &mut f.ws,
        7,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"fixture"})),
    )
    .await?;
    assert!(reply["error"].is_null());
    Ok(())
}

fn script_writes(f: &Fixture, command: &str) -> anyhow::Result<()> {
    let updates: Vec<_> = (0..5)
        .map(|id| {
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id.to_string(),
                "kind": "execute",
                "status": "completed",
                "rawInput": {"command": command},
                "title": command,
            })
        })
        .collect();
    let path = f.daemon.tmp.path().join("updates.json");
    std::fs::write(&path, serde_json::to_vec(&updates)?)?;
    register_fake_harness(
        &f.daemon.handle,
        "echo",
        None,
        vec!["--turn-updates".into(), path.display().to_string()],
    );
    Ok(())
}

#[tokio::test]
async fn writes_to_shared_parent_refresh_only_the_spec() -> anyhow::Result<()> {
    let issue =
        json!({"title":"Reader","state":"open","parent_issue_url":"API_BASE/repos/a/b/issues/1"});
    let updated = json!({"title":"Updated","state":"closed","_after_ms":150});
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![(200, issue), (200, spec()), (200, updated)],
        Some(200),
        None,
    )
    .await?;
    script_writes(
        &f,
        "gh api -X POST repos/a/b/issues/1/sub_issues -F sub_issue_id=2",
    )?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    prompt_writes(&mut f, &id).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let p = f.progress(&id, "ticket").await?;
            assert_eq!(p["binding"]["number"], 42);
            if p["ticket"]["spec"]["title"] == "Updated" {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    // The fake server closed after the merged read. A queued duplicate would
    // produce a network error at the next merge boundary (5x 200 ms).
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(f.progress(&id, "ticket").await?["error_reason"].is_null());
    assert_eq!(f.finish().await?[2], "GET /repos/a/b/issues/1 HTTP/1.1");
    Ok(())
}

#[tokio::test]
async fn writes_wait_until_the_host_budget_resets() -> anyhow::Result<()> {
    let mut initial = spec();
    initial["_headers"] = "x-ratelimit-remaining: 499\r\nx-ratelimit-reset: RESET\r\n".into();
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![
            (200, initial),
            (
                200,
                json!({"title":"Updated","state":"closed","_after_ms":1800}),
            ),
        ],
        Some(200),
        None,
    )
    .await?;
    script_writes(&f, "gh issue edit 42 --add-label done")?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    prompt_writes(&mut f, &id).await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if f.progress(&id, "ticket").await?["ticket"]["title"] == "Updated" {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    f.finish().await?;
    Ok(())
}

async fn header_delays_manual(header: &str) -> anyhow::Result<()> {
    let mut first = spec();
    first["_headers"] = format!("{header}: 2\r\n").into();
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![
            (200, first),
            (200, json!({"title":"New","state":"open","_after_ms":1800})),
        ],
        Some(200),
        None,
    )
    .await?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    let reply = send_rpc(
        &mut f.ws,
        7,
        "session.progress.refresh",
        Some(json!({"session_id":id})),
    )
    .await?;
    assert_eq!(reply["result"]["progress"]["ticket"]["title"], "New");
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn retry_after_delays_manual_refresh() -> anyhow::Result<()> {
    header_delays_manual("retry-after").await
}

#[tokio::test]
async fn poll_interval_delays_refresh() -> anyhow::Result<()> {
    header_delays_manual("x-poll-interval").await
}

#[tokio::test]
async fn hidden_ticket_skips_timer_then_refreshes_when_shown() -> anyhow::Result<()> {
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![
            (200, spec()),
            (200, json!({"title":"Visible","state":"open"})),
        ],
        Some(20),
        Some(200),
    )
    .await?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    let mut other = f.daemon.connect().await?;
    initialize_v3(&mut other, 1).await?;
    let subscribed = send_rpc(
        &mut other,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id})),
    )
    .await?;
    assert!(subscribed["error"].is_null());
    drop(other);
    for ids in [json!([id]), json!([])] {
        let reply = send_rpc(
            &mut f.ws,
            5,
            "session.progress.shown",
            Some(json!({"session_ids":ids})),
        )
        .await?;
        assert!(reply["error"].is_null());
    }
    // 5x the 200 ms refresh timer: a hidden Ticket must stay stale.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        f.progress(&id, "ticket").await?["ticket"]["title"],
        "Roadmap"
    );
    let reply = send_rpc(
        &mut f.ws,
        6,
        "session.progress.shown",
        Some(json!({"session_ids":[id]})),
    )
    .await?;
    assert!(reply["error"].is_null());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if f.progress(&id, "ticket").await?["ticket"]["title"] == "Visible" {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn subscription_refreshes_after_sixty_seconds() -> anyhow::Result<()> {
    let mut f = Fixture::new_with_timers(
        Some(&token()),
        vec![
            (200, spec()),
            (
                200,
                json!({"title":"Timer","state":"closed","_after_ms":250}),
            ),
        ],
        Some(20),
        Some(300),
    )
    .await?;
    let id = f.bind().await?;
    f.progress(&id, "ticket").await?;
    let reply = send_rpc(
        &mut f.ws,
        5,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id})),
    )
    .await?;
    assert!(reply["error"].is_null());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if f.progress(&id, "ticket").await?["ticket"]["title"] == "Timer" {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await??;
    f.finish().await?;
    Ok(())
}

#[tokio::test]
async fn pin_validates_once_and_preserves_observations() -> anyhow::Result<()> {
    let mut f = Fixture::new(
        Some(&token()),
        vec![
            (200, spec()),
            (404, json!({})),
            (200, spec()),
            (200, spec()),
            (200, spec()),
        ],
    )
    .await?;
    let id = f.bind().await?;
    let original = f.progress(&id, "ticket").await?;
    let pin = "session.progress.pin";
    let bad = send_rpc(
        &mut f.ws,
        5,
        pin,
        Some(json!({"session_id":id,"ticket":"#999"})),
    )
    .await?;
    assert_eq!(
        bad["error"]["code"],
        zaino_protocol::UNKNOWN_TICKET,
        "{bad}"
    );
    assert_eq!(f.progress(&id, "ticket").await?, original);
    let ok = send_rpc(
        &mut f.ws,
        6,
        pin,
        Some(json!({"session_id":id,"ticket":"a/b#77"})),
    )
    .await?;
    assert_eq!(
        ok["result"]["progress"]["binding"],
        json!({"repo":"a/b","number":77,"source":"pin"}),
        "{ok}"
    );
    drop(f.ws);
    f.daemon.handle.shutdown().await;
    f.daemon = SessionTestHarness::start_with_github(f.daemon.tmp, false, Some(f.api)).await?;
    f.ws = f.daemon.connect().await?;
    initialize_v3(&mut f.ws, 1).await?;
    let restored = f.progress(&id, "ticket").await?;
    assert_eq!(restored["pinned"], true);
    assert_eq!(restored["binding"]["number"], 77);
    let none = send_rpc(
        &mut f.ws,
        7,
        pin,
        Some(json!({"session_id":id,"ticket":null})),
    )
    .await?;
    assert_eq!(none["result"]["progress"]["pinned"], true);
    assert!(none["result"]["progress"]["binding"].is_null());
    let back = send_rpc(
        &mut f.ws,
        8,
        "session.progress.unpin",
        Some(json!({"session_id":id})),
    )
    .await?;
    assert_eq!(back["result"]["progress"]["binding"], original["binding"]);
    f.progress(&id, "ticket").await?;
    assert_eq!(f.finish().await?.len(), 5);
    Ok(())
}
#[expect(
    clippy::disallowed_methods,
    reason = "The HTTP fixture reads headers from the local test client one line at a time"
)]
async fn read_request(s: &mut BufReader<tokio::net::TcpStream>) -> anyhow::Result<String> {
    let mut request = String::new();
    loop {
        let mut line = String::new();
        if s.read_line(&mut line).await? == 0 || line == "\r\n" {
            break;
        }
        request.push_str(&line);
    }
    Ok(request)
}
