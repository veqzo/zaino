//! Exercise the release Daemon from the isolated measurement directory.
use anyhow::{Context as _, ensure};
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest as _},
};
use zaino_protocol::{DaemonAuth, PROTOCOL_VERSION};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let addr: std::net::SocketAddr = std::env::var("ZAINO_BIND")?.parse()?;
    ensure!(addr.ip().is_loopback());
    let token = std::fs::read_to_string("data/auth-token")?;
    let mut request = format!("ws://{addr}").into_client_request()?;
    let key = request
        .headers()
        .get("Sec-WebSocket-Key")
        .context("upgrade key")?;
    let credential = DaemonAuth::new(token.trim()).upgrade_token(key.as_bytes());
    request.headers_mut().insert(
        http::header::AUTHORIZATION,
        format!("Bearer {credential}").parse()?,
    );
    let (mut socket, _) = connect_async(request).await?;
    let mode = std::env::args().nth(1).context("mode")?;
    let mut workspace = Value::Null;
    let mut session = Value::Null;
    for id in 1..=4 {
        let (method, params) = match id {
            1 => (
                "initialize",
                json!({"protocol_version":PROTOCOL_VERSION,"nonce":([42_u8;32]),"client_name":"measure","client_version":"0.1.0","capabilities":{"live_notifications":true,"session_progress":true}}),
            ),
            2 if mode == "archives" => ("session.list", json!({"include_archived":true})),
            2 => (
                "workspace.add",
                json!({"path":std::env::current_dir()?.join("repo")}),
            ),
            3 => (
                "session.create",
                json!({"workspace_id":workspace,"harness":"agy","title":"Measure"}),
            ),
            _ => (
                "session.prompt",
                json!({"session_id":session,"text":"measure"}),
            ),
        };
        let payload = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        socket
            .send(Message::Text(payload.to_string().into()))
            .await?;
        let result = loop {
            let frame = socket.next().await.context("connection closed")??;
            if let Message::Text(text) = frame {
                let reply: Value = serde_json::from_str(&text)?;
                if reply["id"] == id {
                    ensure!(reply["error"].is_null(), "{method} failed");
                    break reply["result"].clone();
                }
            }
        };
        match id {
            1 if mode == "ready" => break,
            2 if mode == "archives" => {
                ensure!(
                    result["sessions"]
                        .as_array()
                        .context("sessions")?
                        .iter()
                        .filter(|s| s["archived"] == true)
                        .count()
                        == 300
                );
                break;
            }
            2 => workspace = result["workspace"]["id"].clone(),
            3 => session = result["session"]["id"].clone(),
            _ => {}
        }
    }
    Ok(())
}
