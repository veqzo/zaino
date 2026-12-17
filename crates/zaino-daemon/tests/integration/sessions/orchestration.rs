use super::*;

#[tokio::test]
async fn orchestration_requires_role_opt_in() -> anyhow::Result<()> {
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    std::fs::create_dir_all(home.join(".zaino/roles"))?;
    std::fs::write(
        home.join(".zaino/roles/lead.toml"),
        "name = 'Lead'\ninclude_mcp = ['orchestration']\n",
    )?;
    for role in ["Default", "lead"] {
        params["role"] = json!(role);
        let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params.clone())).await?;
        assert!(created["error"].is_null(), "{created}");
        let launch: Value =
            serde_json::from_slice(&std::fs::read(home.join("repo/launch-record.json"))?)?;
        let path = Path::new(launch["argv"][5].as_str().context("config dir")?)
            .join("config/mcp_config.json");
        let config: Value = if path.exists() {
            serde_json::from_slice(&std::fs::read(path)?)?
        } else {
            Value::Null
        };
        assert_eq!(
            config["mcpServers"]["orchestration"].is_object(),
            role == "lead"
        );
    }
    Ok(())
}
