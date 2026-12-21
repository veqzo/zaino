use super::*;

#[tokio::test]
#[ignore = "#207 requires ZAINO_AGY and native login"]
async fn real_agy_lead() -> anyhow::Result<()> {
    let (daemon, mut ws, mut params) =
        agy_fixture_with_args(&std::env::var("ZAINO_AGY")?, &[]).await?;
    let home = daemon.tmp.path();
    std::fs::create_dir_all(home.join(".zaino/roles"))?;
    std::fs::write(
        home.join(".zaino/roles/lead.toml"),
        "name='Lead'\ninclude_mcp=['orchestration']",
    )?;
    std::fs::write(home.join(".zaino/roles/scout.toml"), "name='Scout'")?;
    std::fs::write(
        home.join(".zaino/lineups/live.toml"),
        "[roles.lead]\nharness='agy'\n[roles.scout]\nharness='agy'",
    )?;
    let activated = send_rpc(&mut ws, 2, "lineup.activate", Some(json!({"id":"live"}))).await?;
    anyhow::ensure!(activated["error"].is_null(), "activation");
    params["role"] = json!("lead");
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let id = created["result"]["session"]["id"]
        .as_str()
        .context("creation")?;
    let prompt = concat!(
        "Use only orchestration create_session role scout with prompt ",
        "'Compute 123 times 3. Reply only BIRD- followed by the number. Use no tools.' ",
        "Then use get_session to retrieve and relay its exact result. ",
        "If tools unavailable reply NO_TOOLS."
    );
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":prompt})),
    )
    .await?;
    anyhow::ensure!(prompted["error"].is_null(), "prompt");
    let mut created_child = false;
    let mut retrieved = false;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..240 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let replay = send_rpc(
            &mut ws,
            5,
            METHOD_SESSION_SUBSCRIBE,
            Some(json!({"session_id":id})),
        )
        .await?;
        let mut answer = String::new();
        for row in replay["result"]["events"].as_array().context("events")? {
            let e = &row["event"];
            if e["kind"] == "agent_message_chunk" {
                answer.push_str(e["text"].as_str().unwrap_or_default());
            }
            if e["kind"] == "permission_requested" && seen.insert(e["request_id"].to_string()) {
                let title = e["title"].as_str().context("title")?;
                let create = title.contains("create_session");
                let get = title.contains("get_session");
                anyhow::ensure!(create || get, "unexpected permission");
                let approved = send_rpc(
                    &mut ws,
                    6,
                    METHOD_SESSION_PERMISSION,
                    Some(json!({"session_id":id,"request_id":e["request_id"],"decision":"allow"})),
                )
                .await?;
                anyhow::ensure!(approved["error"].is_null(), "permission refused");
                created_child |= create;
                retrieved |= get;
            }
        }
        anyhow::ensure!(!answer.contains("NO_TOOLS"), "NO_TOOLS");
        if answer.contains("BIRD-369") && created_child && retrieved {
            break;
        }
    }
    anyhow::ensure!(created_child && retrieved, "permissions");
    drop(ws);
    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let list = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let sessions = list["result"]["sessions"].as_array().context("sessions")?;
    anyhow::ensure!(sessions.len() == 2, "missing child");
    for s in sessions {
        anyhow::ensure!(s["id"] == id || s["role"] == "scout", "role");
        let replay = send_rpc(
            &mut ws,
            3,
            METHOD_SESSION_SUBSCRIBE,
            Some(json!({"session_id":s["id"]})),
        )
        .await?;
        let answer: String = replay["result"]["events"]
            .as_array()
            .context("replay")?
            .iter()
            .map(|r| &r["event"])
            .filter(|e| e["kind"] == "agent_message_chunk")
            .filter_map(|e| e["text"].as_str())
            .collect();
        anyhow::ensure!(answer.contains("BIRD-369"), "result");
    }
    Ok(())
}
