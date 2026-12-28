use super::*;

#[tokio::test]
async fn lineup_activation_checks_login_and_persists_per_daemon() -> anyhow::Result<()> {
    let (daemon, mut ws, _) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    let definition = home.join(".zaino/lineups/agy-only.toml");
    let source = "name = 'agy only'\n[roles.Default]\nharness = 'agy'\n";
    std::fs::write(&definition, source)?;
    let listed = send_rpc(&mut ws, 3, "lineup.list", None).await?;
    assert_eq!(listed["result"]["lineups"][0]["id"], "agy-only");
    assert!(listed["result"]["active_id"].is_null());

    if cfg!(target_os = "linux") {
        let refused = send_rpc(
            &mut ws,
            4,
            "lineup.activate",
            Some(json!({"id": "agy-only"})),
        )
        .await?;
        assert!(
            refused["error"]["message"]
                .as_str()
                .context("missing refusal")?
                .contains("antigravity-oauth-token")
        );
        assert!(!home.join("config/active-lineup.toml").exists());
    }
    agy_test_login(home)?;
    let activated = send_rpc(
        &mut ws,
        5,
        "lineup.activate",
        Some(json!({"id": "agy-only"})),
    )
    .await?;
    assert_eq!(activated["result"]["active_id"], "agy-only");
    assert_eq!(std::fs::read_to_string(definition)?, source);

    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let listed = send_rpc(&mut ws, 2, "lineup.list", None).await?;
    assert_eq!(listed["result"]["active_id"], "agy-only");

    let other = SessionTestHarness::start().await?;
    let mut other_ws = other.connect().await?;
    initialize_v3(&mut other_ws, 1).await?;
    let listed = send_rpc(&mut other_ws, 2, "lineup.list", None).await?;
    assert_eq!(listed["result"]["lineups"], json!([]));
    assert!(listed["result"]["active_id"].is_null());
    Ok(())
}

#[tokio::test]
async fn lineup_switch_preserves_running_sessions_and_applies_to_new_sessions() -> anyhow::Result<()>
{
    let (daemon, _, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    let program = toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned());
    std::fs::write(
        settings,
        format!(
            "{existing}\n[programs.claude-agent-acp]\ncommand = {program}\nargs = [\"--scenario\", \"config_options\"]\n[usage.claude]\nbase_url = 'http://127.0.0.1:0'\n"
        ),
    )?;
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    let lineups = home.join(".zaino/lineups");
    std::fs::write(
        lineups.join("agy-only.toml"),
        "[roles.Default]\nharness = 'agy'\n",
    )?;
    std::fs::write(
        lineups.join("claude-only.toml"),
        "[roles.Default]\nharness = 'claude'\nmodel = 'deep'\n",
    )?;

    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let active = send_rpc(
        &mut ws,
        2,
        "lineup.activate",
        Some(json!({"id": "agy-only"})),
    )
    .await?;
    assert_eq!(active["result"]["active_id"], "agy-only");
    params
        .as_object_mut()
        .context("Session create params")?
        .remove("harness");
    let old = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert_eq!(old["result"]["session"]["harness"], "agy", "{old}");
    assert_eq!(old["result"]["session"]["lineup_id"], "agy-only");

    let switch = send_rpc(
        &mut ws,
        4,
        "lineup.activate",
        Some(json!({"id": "claude-only"})),
    )
    .await?;
    assert_eq!(switch["result"]["active_id"], "claude-only");
    let after_switch = send_rpc(&mut ws, 5, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert_eq!(
        after_switch["result"]["session"]["harness"], "claude",
        "{after_switch}"
    );
    assert_eq!(
        after_switch["result"]["session"]["lineup_id"],
        "claude-only"
    );
    assert_eq!(
        after_switch["result"]["session"]["model"]["current_id"],
        "deep"
    );

    params["model"] = json!("fast");
    let overridden = send_rpc(&mut ws, 8, METHOD_SESSION_CREATE, Some(params)).await?;
    assert_eq!(
        overridden["result"]["session"]["model"]["current_id"],
        "fast"
    );
    assert_eq!(overridden["result"]["session"]["lineup_id"], "claude-only");

    let old_session = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_GET,
        Some(json!({"session_id": old["result"]["session"]["id"]})),
    )
    .await?;
    assert_eq!(old_session["result"]["session"]["harness"], "agy");
    assert_eq!(old_session["result"]["session"]["lineup_id"], "agy-only");
    let prompted = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": old["result"]["session"]["id"], "text": "Still here"})),
    )
    .await?;
    assert_eq!(prompted["result"]["session"]["harness"], "agy");
    Ok(())
}

#[tokio::test]
async fn lineup_change_notifies_other_initialized_clients() -> anyhow::Result<()> {
    let (daemon, mut ws, _) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    std::fs::write(
        home.join(".zaino/lineups/agy.toml"),
        "[roles.Default]\nharness = 'agy'\n",
    )?;
    let mut observer = daemon.connect().await?;
    let init = initialize_v3(&mut observer, 1).await?;
    assert_eq!(init["result"]["capabilities"]["lineups"], true);

    let result = send_rpc(&mut ws, 3, "lineup.activate", Some(json!({"id": "agy"}))).await?;
    let notification = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = observer.next().await {
            let Message::Text(payload) = message? else {
                continue;
            };
            let payload: Value = serde_json::from_str(&payload)?;
            if payload["method"] == "lineup.changed" {
                return Ok(payload);
            }
        }
        anyhow::bail!("observer disconnected");
    })
    .await??;
    assert_eq!(notification["params"]["active_id"], "agy");
    assert_eq!(notification["params"], result["result"]);
    Ok(())
}

#[tokio::test]
async fn lineup_rejects_an_unavailable_program() -> anyhow::Result<()> {
    let (daemon, mut ws, _) = agy_fixture("./nonexistent-acp-program").await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    std::fs::write(
        home.join(".zaino/lineups/agy.toml"),
        "[roles.Default]\nharness = 'agy'\n",
    )?;
    let result = send_rpc(&mut ws, 3, "lineup.activate", Some(json!({"id": "agy"}))).await?;
    assert!(
        result["error"]["message"]
            .as_str()
            .context("missing refusal")?
            .contains("program")
    );
    assert!(!home.join("config/active-lineup.toml").exists());
    Ok(())
}

#[tokio::test]
async fn lineup_refusal_keeps_previous_selection() -> anyhow::Result<()> {
    let (daemon, mut ws, _) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    std::fs::write(
        home.join(".zaino/lineups/agy.toml"),
        "[roles.Default]\nharness = 'agy'\n",
    )?;
    std::fs::write(
        home.join(".zaino/lineups/bad.toml"),
        "[roles.Default]\nharness = 'invalid'\n",
    )?;
    let result = send_rpc(&mut ws, 3, "lineup.activate", Some(json!({"id": "agy"}))).await?;
    assert_eq!(result["result"]["active_id"], "agy");
    let previous = std::fs::read(home.join("config/active-lineup.toml"))?;
    let rejected = send_rpc(&mut ws, 4, "lineup.activate", Some(json!({"id": "bad"}))).await?;
    assert_eq!(rejected["error"]["code"], DOMAIN_ERROR);
    assert!(
        rejected["error"]["message"]
            .as_str()
            .context("missing refusal")?
            .contains("invalid")
    );
    let listed = send_rpc(&mut ws, 5, "lineup.list", None).await?;
    assert_eq!(listed["result"]["active_id"], "agy");
    assert_eq!(
        previous,
        std::fs::read(home.join("config/active-lineup.toml"))?
    );
    Ok(())
}

#[tokio::test]
async fn lineup_update_saves_a_role_harness_and_model() -> anyhow::Result<()> {
    let (daemon, mut ws, _) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    let definition = home.join(".zaino/lineups/mixed.toml");
    let source = "# keep this comment\nname = 'Mixed'\ndescription = 'Two Roles'\n\n[roles.planner]\nharness = 'claude'\nmodel = 'old'\n\n[roles.reviewer]\nharness = 'codex'\n";
    std::fs::write(&definition, source)?;

    let updated = send_rpc(
        &mut ws,
        3,
        "lineup.update",
        Some(json!({
            "id": "mixed",
            "role": "planner",
            "harness": "agy",
            "model": "custom-7"
        })),
    )
    .await?;
    assert!(updated["error"].is_null(), "{updated}");
    assert_eq!(
        updated["result"]["lineups"][0]["roles"]["planner"],
        json!({"harness": "agy", "model": "custom-7"})
    );
    assert_eq!(
        updated["result"]["lineups"][0]["roles"]["reviewer"],
        json!({"harness": "codex", "model": null})
    );
    let saved = std::fs::read_to_string(&definition)?;
    assert!(saved.contains("# keep this comment"), "{saved}");
    assert!(saved.contains("custom-7"), "{saved}");
    assert!(saved.contains("[roles.reviewer]"), "{saved}");

    let cleared = send_rpc(
        &mut ws,
        4,
        "lineup.update",
        Some(json!({
            "id": "mixed",
            "role": "reviewer",
            "harness": "claude",
            "model": null
        })),
    )
    .await?;
    assert!(cleared["error"].is_null(), "{cleared}");
    assert_eq!(
        cleared["result"]["lineups"][0]["roles"]["reviewer"],
        json!({"harness": "claude", "model": null})
    );

    let before = std::fs::read(&definition)?;
    let refused = send_rpc(
        &mut ws,
        5,
        "lineup.update",
        Some(json!({
            "id": "mixed",
            "role": "ghost",
            "harness": "claude",
            "model": "x"
        })),
    )
    .await?;
    assert_eq!(refused["error"]["code"], DOMAIN_ERROR);
    assert_eq!(std::fs::read(&definition)?, before);
    Ok(())
}

#[tokio::test]
async fn lineup_reports_a_removed_definition_and_refuses_new_sessions() -> anyhow::Result<()> {
    let (daemon, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    let source = home.join(".zaino/lineups/agy.toml");
    std::fs::write(&source, "[roles.Default]\nharness = 'agy'\n")?;
    let result = send_rpc(&mut ws, 3, "lineup.activate", Some(json!({"id": "agy"}))).await?;
    assert_eq!(result["result"]["active_id"], "agy");
    std::fs::remove_file(source)?;
    let list = send_rpc(&mut ws, 4, "lineup.list", None).await?;
    assert_eq!(list["result"]["active_id"], "agy");
    assert_eq!(list["result"]["lineups"], json!([]));
    let created = send_rpc(&mut ws, 5, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(
        created["error"]["message"]
            .as_str()
            .context("missing refusal")?
            .contains("active Lineup `agy` is missing")
    );
    Ok(())
}
