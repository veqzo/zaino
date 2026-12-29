use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    process::{Command, Stdio},
    time::Duration,
};
use zaino_protocol::{Frame, METHOD_INITIALIZE, PROTOCOL_VERSION, noise};
use zaino_relay::Pairing;

struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_pair_and_reconnect() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", listener.local_addr()?);
    let token = "synthetic-relay-token";
    let relay = tokio::spawn(zaino_relay::serve(listener, Some(token.to_owned())));
    let dir = tempfile::tempdir()?;
    let store = dir.path().join("store");
    zaino_config::init_store(&zaino_config::StoreRoot::new(store.clone()))?;
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
        cmd.env("ZAINO_HOME", dir.path())
            .env("ZAINO_DATA_DIR", dir.path().join("data"))
            .env("ZAINO_CONFIG_DIR", dir.path().join("config"))
            .env("ZAINO_STORE_DIR", &store)
            .env("ZAINO_RELAY_URL", &url)
            .env("ZAINO_RELAY_TOKEN", token);
        cmd
    };
    let request = dir.path().join("data/relay-pair.request");
    std::fs::create_dir_all(dir.path().join("data"))?;
    std::fs::write(&request, b"bad")?;
    let _daemon = Child(
        command()
            .args(["serve", "--bind", "127.0.0.1:0"])
            .stdin(Stdio::piped())
            .spawn()?,
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while request.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let output = command().args(["relay", "pair"]).output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("██"));
    let uri = String::from_utf8(output.stdout)?;
    assert!(!uri.contains(token));
    let pairing = Pairing::parse(uri.trim())?;
    assert_eq!(pairing.relay_url, url);
    let key = noise::generate_keypair()?;
    for secret in [Some(&pairing.one_time_secret), None] {
        let mut client = zaino_relay::open(
            &pairing.relay_url,
            Some(token),
            pairing.daemon_id,
            &pairing.daemon_pubkey,
            &key.private,
            secret,
        )
        .await?;
        let frame = Frame::encode(
            &json!({"jsonrpc":"2.0","id":1,"method":METHOD_INITIALIZE,"params":{"protocol_version":PROTOCOL_VERSION,"nonce":([42_u8;32]),"client_name":"test","client_version":"1","capabilities":{"live_notifications":true}}}),
            METHOD_INITIALIZE,
        )?;
        client.send(&frame).await?;
        let response = tokio::time::timeout(Duration::from_secs(5), client.receive()).await??;
        let reply: Value = serde_json::from_slice(&response)?;
        reply.get("result").context("initialize failed")?;
        if secret.is_some() {
            let stranger = noise::generate_keypair()?;
            for (pin, reason) in [(pairing.daemon_pubkey, "expired"), ([42; 32], "key")] {
                let result = tokio::time::timeout(
                    Duration::from_secs(3),
                    zaino_relay::open(
                        &url,
                        Some(token),
                        pairing.daemon_id,
                        &pin,
                        &stranger.private,
                        Some(&pairing.one_time_secret),
                    ),
                )
                .await?;
                assert!(
                    result
                        .err()
                        .is_some_and(|err| err.to_string().contains(reason))
                );
            }
        } else {
            list_sessions_repeatedly(&mut client).await?;
        }
    }
    relay.abort();
    Ok(())
}

async fn list_sessions_repeatedly(client: &mut zaino_relay::Client) -> Result<()> {
    for id in 2..134 {
        let frame = Frame::encode(
            &json!({"jsonrpc":"2.0","id":id,"method":"session.list","params":{}}),
            "session.list",
        )?;
        client.send(&frame).await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let data = client.receive().await?;
                let response = serde_json::from_slice::<Value>(&data)?;
                if response.get("id").is_none() && response.get("method").is_some() {
                    continue;
                }
                assert_eq!(response["id"], id);
                response.get("result").context("session.list failed")?;
                return Ok::<(), anyhow::Error>(());
            }
        })
        .await??;
    }
    Ok(())
}
