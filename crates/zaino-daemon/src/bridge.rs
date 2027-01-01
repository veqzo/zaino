//! SSH carries bounded WebSocket frames without an HTTP upgrade. Only the
//! Bridge performs the authenticated upgrade and verifies the Daemon proof.

use std::io::Read as _;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::{SinkExt, StreamExt};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{
    Message,
    client::IntoClientRequest,
    http::header::{AUTHORIZATION, SEC_WEBSOCKET_KEY},
    protocol::Role,
};
use tokio_tungstenite::{WebSocketStream, connect_async_with_config};
use zaino_protocol::{DaemonAuth, METHOD_INITIALIZE};

const DEADLINE: Duration = Duration::from_secs(10);

pub(crate) fn run(addr: SocketAddr, path: &Path) -> anyhow::Result<()> {
    let auth = local_auth(addr, path)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(relay(addr, auth));
    // A pending blocking stdin read cannot be cancelled when the Daemon exits.
    runtime.shutdown_background();
    result
}

async fn relay(addr: SocketAddr, auth: DaemonAuth) -> anyhow::Result<()> {
    let mut daemon = connect(addr, &auth).await?;
    let config = crate::server::ws_config();
    let pipes = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
    let mut client = WebSocketStream::from_raw_socket(pipes, Role::Server, Some(config)).await;
    let initialized = timeout(DEADLINE, async {
        let first = client.next().await.context("missing initialize")??;
        let rpc: serde_json::Value = serde_json::from_str(first.to_text()?)?;
        ensure!(rpc["method"] == METHOD_INITIALIZE, "expected initialize");
        let nonce = serde_json::from_value(rpc["params"]["nonce"].clone())?;
        daemon.send(first).await?;
        let reply = daemon.next().await.context("missing initialize result")??;
        let response: serde_json::Value = serde_json::from_str(reply.to_text()?)?;
        let success = response.get("error").is_none();
        if success {
            let proof = serde_json::from_value(response["result"]["daemon_proof"].clone())?;
            ensure!(
                auth.verify_daemon_proof(&nonce, &proof),
                "invalid Daemon proof"
            );
        }
        client.send(reply).await?;
        Ok::<_, anyhow::Error>(success)
    })
    .await??;
    if !initialized {
        return Ok(());
    }
    loop {
        tokio::select! {
            incoming=client.next()=>match incoming.transpose()? {
                None|Some(Message::Close(_))=>return Ok(()),
                Some(frame)=>timeout(DEADLINE,daemon.send(frame)).await??,
            },
            incoming=daemon.next()=>match incoming.transpose()? {
                None|Some(Message::Close(_))=>return Ok(()),
                Some(frame)=>timeout(DEADLINE,client.send(frame)).await??,
            }
        }
    }
}

pub(crate) fn local_auth(addr: SocketAddr, path: &Path) -> anyhow::Result<DaemonAuth> {
    ensure!(addr.ip().is_loopback(), "Bridge requires loopback");
    let mut file = std::fs::File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            anyhow::bail!("insecure token permissions");
        }
    }
    let mut token = String::new();
    file.read_to_string(&mut token)?;
    ensure!(!token.trim().is_empty(), "empty token");
    Ok(DaemonAuth::new(token.trim()))
}
pub(crate) type Socket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
pub(crate) async fn connect(addr: SocketAddr, auth: &DaemonAuth) -> anyhow::Result<Socket> {
    let mut request = format!("ws://{addr}").into_client_request()?;
    let key = request
        .headers()
        .get(SEC_WEBSOCKET_KEY)
        .context("missing WebSocket key")?;
    let mut bearer =
        http::HeaderValue::from_str(&format!("Bearer {}", auth.upgrade_token(key.as_bytes())))?;
    bearer.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, bearer);
    let config = crate::server::ws_config();
    let (daemon, _) = timeout(
        DEADLINE,
        connect_async_with_config(request, Some(config), false),
    )
    .await?
    .map_err(|err| match err {
        tokio_tungstenite::tungstenite::Error::Io(io)
            if io.kind() == std::io::ErrorKind::ConnectionRefused =>
        {
            anyhow::anyhow!("no running Daemon at {addr}: {io}")
        }
        tokio_tungstenite::tungstenite::Error::Http(response)
            if matches!(response.status().as_u16(), 401 | 403) =>
        {
            anyhow::anyhow!(
                "Daemon refused the authentication token (HTTP {})",
                response.status()
            )
        }
        other => anyhow::Error::from(other),
    })?;
    Ok(daemon)
}
