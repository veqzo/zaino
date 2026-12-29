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
    let stale = dir.path().join("data/relay-pair-123");
    std::fs::write(&stale, b"synthetic")?;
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
    assert!(!stale.exists());
    assert!(!uri.contains(token));
    let pairing = Pairing::parse(uri.trim())?;
    assert_eq!(pairing.relay_url, url);
    check_refusals(&pairing, token).await?;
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
            &json!({"jsonrpc":"2.0","id":1,"method":METHOD_INITIALIZE,"params":{"protocol_version":PROTOCOL_VERSION,"nonce":([42_u8;32]),"client_name":"te\n\u{202e}st","client_version":"1","capabilities":{"live_notifications":true}}}),
            METHOD_INITIALIZE,
        )?;
        client.send(&frame).await?;
        let response = tokio::time::timeout(Duration::from_secs(5), client.receive()).await??;
        let reply: Value = serde_json::from_slice(&response)?;
        reply.get("result").context("initialize failed")?;
        let listed = command().args(["relay", "list"]).output()?;
        assert!(
            listed.status.success(),
            "{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let listing = String::from_utf8(listed.stdout)?;
        let (id, name) = listing
            .trim_end()
            .split_once('\t')
            .context("missing Client")?;
        assert_eq!(name, "test");
        assert_ne!(id, "");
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
            revoke_second_client(&mut client, id, token, &url).await?;
            let revoked = command().args(["relay", "revoke", id]).output()?;
            assert!(
                revoked.status.success(),
                "{}",
                String::from_utf8_lossy(&revoked.stderr)
            );
            assert_closed(&mut client).await?;
            let remaining = command().args(["relay", "list"]).output()?;
            assert!(remaining.status.success());
            assert_eq!(remaining.stdout, b"");
            assert!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    zaino_relay::open(
                        &url,
                        Some(token),
                        pairing.daemon_id,
                        &pairing.daemon_pubkey,
                        &key.private,
                        None
                    )
                )
                .await?
                .is_err()
            );

            failed_acknowledgement(command(), dir.path(), token, &key.private, id).await?;
        }
    }
    let file = dir.path().join("data/paired_clients.json");
    std::fs::write(&file, b"[broken")?;
    let failed = command().args(["relay", "list"]).output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("paired_clients.json"));
    assert_eq!(std::fs::read(file)?, b"[broken");
    relay.abort();
    Ok(())
}

async fn check_refusals(pairing: &Pairing, token: &str) -> Result<()> {
    let url = &pairing.relay_url;
    let mut refused = Vec::new();
    for _ in 0..33 {
        let mut peer = zaino_relay::connect_client(url, Some(token), pairing.daemon_id).await?;
        peer.send(peer.client_id(), b"bad hello").await?;
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), peer.recv())
                .await??
                .1,
            [0]
        );
        refused.push(peer);
    }
    for mut peer in refused {
        assert!(
            tokio::time::timeout(Duration::from_secs(2), peer.recv())
                .await?
                .is_err()
        );
    }
    Ok(())
}

async fn revoke_second_client(
    client: &mut zaino_relay::Client,
    id: &str,
    token: &str,
    url: &str,
) -> Result<()> {
    let clients = manage(client, json!({"action":"list"})).await?;
    assert_eq!(clients["clients"], json!([{"id":id,"name":"test"}]));
    let invitation = manage(client, json!({"action":"pair"})).await?;
    let other = Pairing::parse(invitation["uri"].as_str().context("missing URI")?)?;
    let second_key = noise::generate_keypair()?;
    let mut second = zaino_relay::open(
        url,
        Some(token),
        other.daemon_id,
        &other.daemon_pubkey,
        &second_key.private,
        Some(&other.one_time_secret),
    )
    .await?;
    let both = manage(client, json!({"action":"list"})).await?;
    let after = manage(
        client,
        json!({"action":"revoke","client":both["clients"][1]["id"]}),
    )
    .await?;
    assert_eq!(after["clients"], clients["clients"]);
    assert_closed(&mut second).await?;

    Ok(())
}

struct Clock;
impl zaino_config::RetryClock for Clock {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

async fn failed_acknowledgement(
    mut command: Command,
    dir: &std::path::Path,
    token: &str,
    private: &[u8],
    id: &str,
) -> Result<()> {
    let fresh = command.args(["relay", "pair"]).output()?;
    let fresh = Pairing::parse(String::from_utf8(fresh.stdout)?.trim())?;
    let mut paired = zaino_relay::open(
        &fresh.relay_url,
        Some(token),
        fresh.daemon_id,
        &fresh.daemon_pubkey,
        private,
        Some(&fresh.one_time_secret),
    )
    .await?;
    // Refuse the CLI acknowledgement after the allow-list commit.
    std::fs::create_dir(dir.join("data/relay-pair-42"))?;
    zaino_config::write_bytes_atomic_nofollow(
        &dir.join("data/relay-pair.request"),
        &serde_json::to_vec(&json!([42,{"action":"revoke","client":id}]))?,
        zaino_config::FilePermissions::UserOnly,
        &Clock,
    )?;
    assert_closed(&mut paired).await?;
    // Revocation cancels the socket before persisting the updated allow-list.
    let clients = dir.join("data/paired_clients.json");
    let request = dir.join("data/relay-pair.request");
    tokio::time::timeout(Duration::from_secs(3), async {
        while request.exists()
            || std::fs::read_to_string(&clients).is_ok_and(|text| text.trim() != "[]")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;

    Ok(())
}

async fn manage(client: &mut zaino_relay::Client, params: Value) -> Result<Value> {
    let method = "relay.manage";
    client
        .send(&Frame::encode(
            &json!({"jsonrpc":"2.0","id":200,"method":method,"params":params}),
            method,
        )?)
        .await?;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let frame: Value = serde_json::from_slice(&client.receive().await?)?;
            if frame["id"] == 200 {
                return frame.get("result").cloned().context("relay.manage failed");
            }
        }
    })
    .await?
}

async fn assert_closed(client: &mut zaino_relay::Client) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(bytes) = client.receive().await {
            let frame: Value = serde_json::from_slice(&bytes)?;
            assert!(frame.get("id").is_none());
        }
        Ok(())
    })
    .await?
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

#[tokio::test]
async fn relay_offline_revoke() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path().join("store");
    zaino_config::init_store(&zaino_config::StoreRoot::new(store.clone()))?;
    let data = dir.path().join("data");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", listener.local_addr()?);
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
        cmd.env("ZAINO_HOME", dir.path())
            .env("ZAINO_DATA_DIR", &data)
            .env("ZAINO_CONFIG_DIR", dir.path().join("config"))
            .env("ZAINO_STORE_DIR", &store)
            .env("ZAINO_RELAY_URL", &url);
        cmd
    };
    let _daemon = Child(
        command()
            .args(["serve", "--bind", "127.0.0.1:0"])
            .stdin(Stdio::piped())
            .spawn()?,
    );
    #[expect(
        clippy::disallowed_methods,
        reason = "Integration test accepts one connection and leaves it silent"
    )]
    let _silent = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await??;
    let result = command().args(["relay", "revoke", "unknown"]).output()?;
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("unknown paired Client"),
        "{:?}",
        result.stderr
    );
    Ok(())
}
