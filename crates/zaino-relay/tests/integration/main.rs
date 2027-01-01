use futures_util::{SinkExt, StreamExt};
use ring::signature::KeyPair;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use zaino_relay::{connect_client, connect_daemon, identity, serve};

fn server(token: Option<String>) -> anyhow::Result<String> {
    let listener = zaino_relay::bind("127.0.0.1:0".parse()?)?;
    let url = format!("ws://{}", listener.local_addr()?);
    tokio::spawn(serve(listener, token));
    Ok(url)
}

#[tokio::test]
async fn routes_only_to_addressed_peer() -> anyhow::Result<()> {
    let url = server(None)?;
    let first_key = identity(&[1; 32])?;
    let second_key = identity(&[2; 32])?;
    let mut first = connect_daemon(&url, None, &first_key).await?;
    let mut second = connect_daemon(&url, None, &second_key).await?;
    let mut alice = connect_client(&url, None, first.id()).await?;
    let mut bob = connect_client(&url, None, first.id()).await?;
    let mut carol = connect_client(&url, None, second.id()).await?;
    for (client, value) in [(&mut alice, 1), (&mut bob, 2), (&mut carol, 3)] {
        let daemon = if value == 3 { &mut second } else { &mut first };
        client.send(client.client_id(), &[value]).await?;
        let (id, data) = daemon.recv().await?;
        assert_eq!(data, [value]);
        assert_eq!(id, client.client_id());
        daemon.send(id, &data).await?;
    }
    assert_eq!(carol.recv().await?.1, [3]);
    assert_eq!(bob.recv().await?.1, [2]);
    assert_eq!(alice.recv().await?.1, [1]);
    Ok(())
}

type RegistrationSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn registration(url: &str, owner: &[u8]) -> anyhow::Result<(RegistrationSocket, Vec<u8>)> {
    let (mut ws, _) = connect_async(url).await?;
    let mut claim = vec![1];
    claim.extend(owner);
    ws.send(Message::binary(claim)).await?;
    let challenge = ws
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("missing challenge"))??
        .into_data();
    assert_eq!(challenge.len(), 32);
    let proof = [
        b"zaino/relay/registration/v1\0".as_slice(),
        url.as_bytes(),
        &challenge,
    ]
    .concat();
    Ok((ws, proof))
}

#[tokio::test]
async fn foreign_key_cannot_claim_known_id() -> anyhow::Result<()> {
    let url = server(None)?;
    let owner = identity(&[1; 32])?;
    let mut registered = connect_daemon(&url, None, &owner).await?;
    let mut peer = connect_client(&url, None, registered.id()).await?;
    let foreign = identity(&[2; 32])?;
    let (mut ws, proof) = registration(&url, owner.public_key().as_ref()).await?;
    ws.send(Message::binary(foreign.sign(&proof).as_ref().to_vec()))
        .await?;
    assert!(!matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
    peer.send(peer.client_id(), &[1]).await?;
    assert_eq!(registered.recv().await?.1, [1]);
    Ok(())
}

#[tokio::test]
async fn replayed_registration_cannot_replace_live_route() -> anyhow::Result<()> {
    let url = server(None)?;
    let owner = identity(&[1; 32])?;
    let (mut original, proof) = registration(&url, owner.public_key().as_ref()).await?;
    let signature = owner.sign(&proof).as_ref().to_vec();
    original.send(Message::binary(signature.clone())).await?;
    assert_eq!(
        original.next().await.unwrap()?.into_data().as_ref(),
        &[0; 8]
    );
    let mut registered = connect_daemon(&url, None, &owner).await?;
    let mut peer = connect_client(&url, None, registered.id()).await?;
    let (mut ws, fresh) = registration(&url, owner.public_key().as_ref()).await?;
    assert_ne!(proof, fresh);
    ws.send(Message::binary(signature)).await?;
    assert!(!matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
    peer.send(peer.client_id(), &[1]).await?;
    assert_eq!(registered.recv().await?.1, [1]);
    Ok(())
}

#[tokio::test]
async fn authenticated_replacement_closes_previous_routes() -> anyhow::Result<()> {
    let url = server(None)?;
    let owner = identity(&[1; 32])?;
    let mut old = connect_daemon(&url, None, &owner).await?;
    let mut first = connect_client(&url, None, old.id()).await?;
    let mut second = connect_client(&url, None, old.id()).await?;
    let mut new = connect_daemon(&url, None, &owner).await?;
    let mut peer = connect_client(&url, None, new.id()).await?;
    assert!(old.recv().await.is_err());
    assert!(first.recv().await.is_err());
    assert!(second.recv().await.is_err());
    peer.send(peer.client_id(), &[2]).await?;
    assert_eq!(new.recv().await?.1, [2]);
    Ok(())
}

#[tokio::test]
async fn token_required_for_both_roles() -> anyhow::Result<()> {
    let token = Some("synthetic");
    let url = server(token.map(String::from))?;
    let key = identity(&[1; 32])?;
    for bad in [None, Some("incorrect")] {
        assert!(connect_daemon(&url, bad, &key).await.is_err());
    }
    let daemon = connect_daemon(&url, token, &key).await?;
    for bad in [None, Some("incorrect")] {
        assert!(connect_client(&url, bad, daemon.id()).await.is_err());
    }
    connect_client(&url, token, daemon.id()).await?;
    Ok(())
}

async fn pair() -> anyhow::Result<(zaino_relay::Connection, zaino_relay::Connection)> {
    let url = server(None)?;
    let daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let client = connect_client(&url, None, daemon.id()).await?;
    Ok((daemon, client))
}

#[tokio::test]
async fn simultaneous_large_frames() -> anyhow::Result<()> {
    async fn exchange(
        peer: &mut zaino_relay::Connection,
        id: zaino_protocol::relay::ClientId,
        byte: u8,
    ) -> anyhow::Result<()> {
        // A maximum-size RPC frame takes 17 Noise records.
        for _ in 0..17 {
            peer.send(id, &vec![byte; 65535]).await?;
        }
        for _ in 0..17 {
            assert_eq!(peer.recv().await?.1, vec![3 - byte; 65535]);
        }
        Ok(())
    }
    let (mut daemon, mut client) = pair().await?;
    let id = client.client_id();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::try_join!(exchange(&mut daemon, id, 1), exchange(&mut client, id, 2))
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn size_boundary() -> anyhow::Result<()> {
    let (mut daemon, mut client) = pair().await?;
    let payload = vec![42; 65536];
    client.send(client.client_id(), &payload).await?;
    assert_eq!(daemon.recv().await?.1, payload);
    client.send(client.client_id(), &vec![42; 65537]).await?;
    tokio::select! {
        msg = client.recv() => assert!(msg.is_err()),
        msg = daemon.recv() => anyhow::bail!("oversize delivered: {}",msg?.1.len())
    }
    Ok(())
}

#[tokio::test]
async fn rate_boundary() -> anyhow::Result<()> {
    let (mut daemon, mut client) = pair().await?;
    for n in 0..128 {
        client.send(client.client_id(), &[n]).await?;
        assert_eq!(daemon.recv().await?.1, [n]);
    }
    client.send(client.client_id(), &[128]).await?;
    tokio::select! {
        msg = client.recv() => assert!(msg.is_err()),
        msg = daemon.recv() => anyhow::bail!("above rate delivered: {:?}",msg?)
    }
    Ok(())
}

#[tokio::test]
async fn secure_connection_refuses_plaintext_endpoint() -> anyhow::Result<()> {
    let url = server(None)?.replacen("ws://", "wss://", 1);
    assert!(
        connect_daemon(&url, None, &identity(&[1; 32])?)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn daemon_delays_record_513_without_disconnect() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut first = connect_client(&url, None, daemon.id()).await?;
    let mut second = connect_client(&url, None, daemon.id()).await?;
    let start = tokio::time::Instant::now();
    for n in 1_u16..=513 {
        let peer = if n % 2 == 0 { &mut first } else { &mut second };
        daemon.send(peer.client_id(), &n.to_be_bytes()).await?;
        assert_eq!(peer.recv().await?.1, n.to_be_bytes());
        if n == 512 {
            assert!(start.elapsed() < std::time::Duration::from_secs(1));
        }
    }
    assert!(start.elapsed() >= std::time::Duration::from_millis(900));
    Ok(())
}

#[tokio::test]
async fn slow_client_does_not_close_other_routes() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let slow = connect_client(&url, None, daemon.id()).await?;
    let mut fast = connect_client(&url, None, daemon.id()).await?;
    let record = vec![42; 65536];
    for _ in 0..256 {
        daemon.send(slow.client_id(), &record).await?;
    }
    daemon.send(fast.client_id(), b"alive").await?;
    assert_eq!(fast.recv().await?.1, b"alive");
    Ok(())
}

#[tokio::test]
async fn relay_orders_lifecycle_and_rejects_forged_control() -> anyhow::Result<()> {
    use zaino_protocol::relay::Event;
    let (mut daemon, mut client) = pair().await?;
    let id = client.client_id();
    client.send(id, b"hello").await?;
    assert_eq!(daemon.recv_event().await?, Event::Attached(id));
    assert_eq!(
        daemon.recv_event().await?,
        Event::Record(id, b"hello".to_vec())
    );
    client.send(0, &[1; 9]).await?;
    assert_eq!(daemon.recv_event().await?, Event::Detached(id));
    assert!(client.recv().await.is_err());
    Ok(())
}

#[test]
fn compose_publishes_the_listener_on_loopback() -> anyhow::Result<()> {
    let compose: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(include_str!("../../../../compose.relay.yaml"))?;
    let relay = &compose["services"]["relay"];
    assert!(include_str!("../../Dockerfile").contains("ENV MALLOC_ARENA_MAX=2"));
    assert_eq!(relay["pids_limit"], 128);
    assert_eq!(relay["cpus"], 2);
    assert_eq!(relay["ulimits"]["nofile"]["hard"], 512);
    for line in include_str!("../../Dockerfile")
        .lines()
        .filter(|s| s.starts_with("FROM "))
    {
        assert!(line.contains("@sha256:"));
    }
    let port = "${ZAINO_RELAY_PORT:-8080}";
    assert_eq!(
        relay["ports"][0].as_str(),
        Some(format!("127.0.0.1:{port}:{port}").as_str())
    );
    assert_eq!(
        relay["environment"]["ZAINO_RELAY_BIND"].as_str(),
        Some(format!("0.0.0.0:{port}").as_str())
    );
    Ok(())
}

// Paused Tokio time otherwise jumps to the next timeout while waiting for TCP.
fn hold_time_during_io() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    })
}

#[tokio::test(start_paused = true)]
async fn slow_reader_survives_burst_and_relay_restart_closes_routes() -> anyhow::Result<()> {
    let clock = hold_time_during_io();
    let listener = zaino_relay::bind("127.0.0.1:0".parse()?)?;
    let url = format!("ws://{}", listener.local_addr()?);
    let server = tokio::spawn(serve(listener, None));
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut slow = connect_client(&url, None, daemon.id()).await?;
    let mut fast = connect_client(&url, None, daemon.id()).await?;
    for n in 0..128 {
        daemon.send(slow.client_id(), &vec![n; 65536]).await?;
    }
    daemon.send(fast.client_id(), &[9]).await?;
    assert_eq!(fast.recv().await?.1, [9]);
    for n in 0..128 {
        assert_eq!(slow.recv().await?.1[0], n);
    }
    server.abort();
    clock.abort();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), daemon.recv())
            .await?
            .is_err()
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn relay_drops_unresponsive_control_route() -> anyhow::Result<()> {
    let clock = hold_time_during_io();
    let url = server(None)?;
    let daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let client = connect_client(&url, None, daemon.id()).await?;
    let mut other = connect_client(&url, None, daemon.id()).await?;
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    let _replacement = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    clock.abort();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), other.recv())
            .await?
            .is_err()
    );
    drop(client);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn silent_relay_expires_in_eight_seconds() -> anyhow::Result<()> {
    let listener = zaino_relay::bind("127.0.0.1:0".parse()?)?;
    let url = format!("ws://{}", listener.local_addr()?);
    let start = tokio::time::Instant::now();
    assert!(
        connect_daemon(&url, None, &identity(&[1; 32])?)
            .await
            .is_err()
    );
    assert!(start.elapsed() <= std::time::Duration::from_millis(8001));
    Ok(())
}

#[tokio::test]
async fn remote_plaintext_token_is_refused_before_connecting() -> anyhow::Result<()> {
    let token = "synthetic-private-value";
    let key = identity(&[1; 32])?;
    let id = zaino_relay::DaemonId::from_public_key([2; 32]);
    for url in [
        "ws://0.0.0.0:0",
        "ws://127.0.0.1.example.com:8080/path",
        "ws://localhost@remote.invalid:80",
        "ws://[2001:db8::1]:8080",
    ] {
        let errors = [
            connect_daemon(url, Some(token), &key).await.err(),
            connect_client(url, Some(token), id).await.err(),
            zaino_relay::open(url, Some(token), id, &[3; 32], &[4; 32], None)
                .await
                .err(),
        ];
        for error in errors {
            let message = error.expect("unsafe connection accepted").to_string();
            assert!(!message.contains(token));
            assert!(message.contains("wss://") && message.contains("token"));
        }
    }
    Ok(())
}

#[test]
fn token_policy_preserves_loopback_tls_and_token_free_endpoints() -> anyhow::Result<()> {
    for url in [
        "ws://localhost",
        "ws://LOCALHOST:9000/path",
        "ws://127.42.0.9:8080",
        "ws://[::1]:8080",
        "wss://remote.invalid",
    ] {
        zaino_relay::validate_endpoint(url, Some("synthetic"))?;
    }
    for token in [None, Some("")] {
        zaino_relay::validate_endpoint("ws://remote.invalid", token)?;
    }
    Ok(())
}

#[tokio::test]
async fn relay_limits_attachments_per_daemon() -> anyhow::Result<()> {
    let url = server(None)?;
    let daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut peers = Vec::new();
    for _ in 0..64 {
        peers.push(connect_client(&url, None, daemon.id()).await?);
    }
    let refusal = connect_client(&url, None, daemon.id())
        .await
        .err()
        .expect("at capacity");
    assert_eq!(refusal.to_string(), "daemon busy");
    let refusal = zaino_relay::open(&url, None, daemon.id(), &[1; 32], &[2; 32], None)
        .await
        .err()
        .expect("at capacity");
    assert_eq!(refusal.to_string(), "daemon busy");
    let other = connect_daemon(&url, None, &identity(&[2; 32])?).await?;
    connect_client(&url, None, other.id()).await?;
    Ok(())
}

#[tokio::test]
async fn relay_limits_unregistered_connections() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut peers = Vec::new();
    for _ in 0..64 {
        peers.push(connect_async(&url).await?);
    }
    let _daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(1), peers[0].0.next()).await?,
        None | Some(Err(_))
    ));
    Ok(())
}

#[tokio::test]
async fn relay_limits_total_connections() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut peers = Vec::new();
    for n in 0..96 {
        peers.push(connect_daemon(&url, None, &identity(&[n; 32])?).await?);
    }
    assert!(connect_async(&url).await.is_err());
    Ok(())
}

#[tokio::test]
async fn relay_excludes_control_frames_from_record_limit() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let (mut client, _) = connect_async(&url).await?;
    let mut hello = vec![0];
    hello.extend(daemon.id().bytes());
    client.send(Message::binary(hello)).await?;
    let mut record = client.next().await.unwrap()?.into_data().to_vec();
    record.push(42);
    for _ in 0..128 {
        client
            .send(Message::Pong(tokio_tungstenite::tungstenite::Bytes::new()))
            .await?;
    }
    client.send(Message::binary(record)).await?;
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(2), daemon.recv())
            .await??
            .1,
        [42]
    );
    Ok(())
}

#[tokio::test]
async fn relay_bounds_control_frames() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let (mut client, _) = connect_async(&url).await?;
    let mut hello = vec![0];
    hello.extend(daemon.id().bytes());
    client.send(Message::binary(hello)).await?;
    let mut record = client.next().await.unwrap()?.into_data().to_vec();
    record.push(42);
    for _ in 0..257 {
        if client
            .send(Message::Pong(tokio_tungstenite::tungstenite::Bytes::new()))
            .await
            .is_err()
        {
            break;
        }
    }
    drop(client.send(Message::binary(record)).await);
    assert!(matches!(
        daemon.recv_event().await?,
        zaino_protocol::relay::Event::Attached(_)
    ));
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), daemon.recv_event()).await??,
        zaino_protocol::relay::Event::Detached(_)
    ));
    Ok(())
}

#[tokio::test]
async fn revocation_after_detach_discards_unread_backlog() -> anyhow::Result<()> {
    use zaino_protocol::relay::{Event, encode};
    let listener = zaino_relay::bind("127.0.0.1:0".parse()?)?;
    let addr = listener.local_addr()?;
    let url = format!("ws://{addr}");
    tokio::spawn(serve(listener, None));
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    // Fit the backlog in the Relay send buffer but not the Client receive window.
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.set_recv_buffer_size(4096)?;
    let (mut client, _) =
        tokio_tungstenite::client_async(&url, socket.connect(addr).await?).await?;
    let mut hello = vec![0];
    hello.extend(daemon.id().bytes());
    client.send(Message::binary(hello)).await?;
    let address = client.next().await.unwrap()?.into_data();
    let id = u64::from_be_bytes(address.as_ref().try_into()?);
    assert_eq!(daemon.recv_event().await?, Event::Attached(id));
    // Exceed the Client receive window across Linux, Windows, and macOS loopback
    // while staying inside the Relay's 512 KiB / 128-record client reserve.
    let count = 64;
    let record = vec![42; 6144];
    for _ in 0..count {
        daemon.send(id, &record).await?;
    }
    daemon.send(0, &encode(id, &[0])).await?;
    assert_eq!(daemon.recv_event().await?, Event::Detached(id));
    daemon.abort_client(id).await?;
    assert_eq!(daemon.recv_event().await?, Event::Aborted(id));
    let mut received = 0;
    while let Some(Ok(Message::Binary(data))) = client.next().await {
        assert_eq!(data, encode(id, &record));
        received += 1;
    }
    assert!(
        received < count,
        "received the entire backlog after revocation"
    );
    Ok(())
}

#[tokio::test]
async fn revocation_closes_only_the_target_route() -> anyhow::Result<()> {
    use zaino_protocol::relay::Event;
    let (mut daemon, mut client) = pair().await?;
    let id = client.client_id();
    assert_eq!(daemon.recv_event().await?, Event::Attached(id));
    daemon.abort_client(id).await?;
    assert_eq!(daemon.recv_event().await?, Event::Detached(id));
    assert_eq!(daemon.recv_event().await?, Event::Aborted(id));
    daemon.abort_client(id).await?;
    assert_eq!(daemon.recv_event().await?, Event::Aborted(id));
    daemon.abort_client(0).await?;
    assert_eq!(daemon.recv_event().await?, Event::Aborted(0));
    assert!(client.recv().await.is_err());
    Ok(())
}

#[tokio::test]
async fn relay_honors_daemon_detach() -> anyhow::Result<()> {
    use zaino_protocol::relay::Event;
    let (mut daemon, mut client) = pair().await?;
    let id = client.client_id();
    assert_eq!(daemon.recv_event().await?, Event::Attached(id));
    daemon
        .send(0, &zaino_protocol::relay::encode(id, &[0]))
        .await?;
    let (event, client_result) = tokio::join!(daemon.recv_event(), client.recv());
    assert_eq!(event?, Event::Detached(id));
    assert!(client_result.is_err());
    Ok(())
}

#[tokio::test]
async fn tenant_backlog_is_bounded() -> anyhow::Result<()> {
    use zaino_protocol::relay::Event;
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut other = connect_daemon(&url, None, &identity(&[2; 32])?).await?;
    let mut healthy = connect_client(&url, None, other.id()).await?;
    let slow = connect_client(&url, None, daemon.id()).await?;
    let record = vec![1; 65536];
    for _ in 0..256 {
        daemon.send(slow.client_id(), &record).await?;
    }
    other.send(healthy.client_id(), b"live").await?;
    assert_eq!(healthy.recv().await?.1, b"live");
    assert_eq!(
        daemon.recv_event().await?,
        Event::Attached(slow.client_id())
    );
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(2), daemon.recv_event()).await??,
        Event::Detached(slow.client_id())
    );
    Ok(())
}

#[tokio::test]
async fn bare_signature_is_refused() -> anyhow::Result<()> {
    let url = server(None)?;
    let key = identity(&[1; 32])?;
    let (mut socket, _) = connect_async(&url).await?;
    let mut claim = vec![1];
    claim.extend(key.public_key().as_ref());
    socket.send(Message::binary(claim)).await?;
    let challenge = socket.next().await.unwrap()?.into_data();
    socket
        .send(Message::binary(key.sign(&challenge).as_ref().to_vec()))
        .await?;
    assert!(!matches!(socket.next().await, Some(Ok(Message::Binary(_)))));
    Ok(())
}

#[tokio::test]
async fn refusals_are_logged_without_tokens_or_floods() -> anyhow::Result<()> {
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Capture::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let url = server(Some("synthetic-secret".into()))?;
    for _ in 0..16 {
        assert!(
            connect_daemon(&url, Some("bad-secret"), &identity(&[1; 32])?)
                .await
                .is_err()
        );
    }
    tokio::task::yield_now().await;
    assert!(
        connect_client(
            &url,
            Some("synthetic-secret"),
            zaino_relay::DaemonId::from_public_key([2; 32])
        )
        .await
        .is_err()
    );
    let mut daemon = connect_daemon(&url, Some("synthetic-secret"), &identity(&[3; 32])?).await?;
    let slow = connect_client(&url, Some("synthetic-secret"), daemon.id()).await?;
    for _ in 0..256 {
        daemon.send(slow.client_id(), &vec![42; 65536]).await?;
    }
    assert!(matches!(
        daemon.recv_event().await?,
        zaino_protocol::relay::Event::Attached(_)
    ));
    assert!(matches!(
        daemon.recv_event().await?,
        zaino_protocol::relay::Event::Detached(_)
    ));
    tokio::task::yield_now().await;
    let text = String::from_utf8(log.0.lock().unwrap().clone())?;
    assert!(text.contains("access denied"), "{text:?}");
    assert!(text.contains("unknown daemon"));
    assert!(!text.contains("secret"));
    assert!(text.contains("record budget full"), "{text}");
    assert!(text.lines().count() <= 3);
    Ok(())
}

#[tokio::test]
async fn detach_flushes_queued_records_before_websocket_close() -> anyhow::Result<()> {
    use zaino_protocol::relay::{Event, encode};
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let (mut client, _) = connect_async(&url).await?;
    let mut hello = vec![0];
    hello.extend(daemon.id().bytes());
    client.send(Message::binary(hello)).await?;
    let Some(Ok(Message::Binary(address))) = client.next().await else {
        anyhow::bail!("missing Client address");
    };
    let id = u64::from_be_bytes(address.as_ref().try_into()?);
    assert_eq!(daemon.recv_event().await?, Event::Attached(id));
    // Keep the Relay on this runtime thread until the whole burst is ready.
    for value in (0..8).rev() {
        daemon.send(id, &[value]).await?;
    }
    daemon.send(0, &encode(id, &[0])).await?;
    // Detached follows socket disposal, so the Client must read before the Relay
    // resets it at the drain deadline. Windows discards unread data on a reset.
    for value in (0..8).rev() {
        assert_eq!(
            client.next().await.transpose()?,
            Some(Message::binary(encode(id, &[value])))
        );
    }
    assert!(matches!(
        client.next().await.transpose()?,
        Some(Message::Close(_))
    ));
    client.flush().await?;
    assert_eq!(daemon.recv_event().await?, Event::Detached(id));
    Ok(())
}

#[tokio::test]
async fn stalled_clients_have_independent_downlinks() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut a = connect_client(&url, None, daemon.id()).await?;
    let mut b = connect_client(&url, None, daemon.id()).await?;
    for _ in 0..120 {
        for client in [&a, &b] {
            daemon.send(client.client_id(), &vec![7; 65536]).await?;
        }
    }
    for client in [&mut a, &mut b] {
        for _ in 0..120 {
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(2), client.recv())
                    .await??
                    .1
                    .len(),
                65536
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn foreign_uplinks_cannot_disconnect_slow_daemon() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut healthy = connect_client(&url, None, daemon.id()).await?;
    let mut peers = Vec::new();
    for _ in 0..3 {
        let mut peer = connect_client(&url, None, daemon.id()).await?;
        for _ in 0..120 {
            if peer.send(peer.client_id(), &vec![7; 65536]).await.is_err() {
                break;
            }
        }
        peers.push(peer);
    }
    healthy.send(healthy.client_id(), b"live").await?;
    loop {
        let (id, data) =
            tokio::time::timeout(std::time::Duration::from_secs(2), daemon.recv()).await??;
        if id == healthy.client_id() {
            assert_eq!(data, b"live");
            break;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stalled_daemon_memory_limit() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut peers = Vec::new();
    let record = vec![3; 65536];
    for n in 0..48 {
        let daemon = connect_daemon(&url, None, &identity(&[n; 32])?).await?;
        let mut client = connect_client(&url, None, daemon.id()).await?;
        for _ in 0..128 {
            if client.send(client.client_id(), &record).await.is_err() {
                break;
            }
        }
        peers.push((daemon, client));
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let status = std::fs::read_to_string("/proc/self/status")?;
    let peak = status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap();
    assert!(peak.split_whitespace().nth(1).unwrap().parse::<usize>()? < 256 * 1024);
    Ok(())
}

async fn incomplete_message_closes(registered: bool) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let url = server(None)?;
    let daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let (mut client, _) = connect_async(&url).await?;
    if registered {
        let mut hello = vec![0];
        hello.extend(daemon.id().bytes());
        client.send(Message::binary(hello)).await?;
        assert!(matches!(client.next().await, Some(Ok(Message::Binary(_)))));
    }
    let mut fragments = [0, 128, 1, 2, 3, 4].repeat(24000);
    fragments[0] = 2;
    drop(client.get_mut().write_all(&fragments).await);
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(1), client.next()).await?,
        None | Some(Err(_))
    ));
    Ok(())
}

#[tokio::test]
async fn incomplete_hello_is_bounded() -> anyhow::Result<()> {
    incomplete_message_closes(false).await
}

#[tokio::test]
async fn incomplete_record_is_bounded() -> anyhow::Result<()> {
    incomplete_message_closes(true).await
}

#[tokio::test]
async fn reconnecting_clients_cannot_spend_another_daemons_reserve() -> anyhow::Result<()> {
    let url = server(None)?;
    let mut honest = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut client = connect_client(&url, None, honest.id()).await?;
    let stalled = [
        connect_daemon(&url, None, &identity(&[2; 32])?).await?,
        connect_daemon(&url, None, &identity(&[3; 32])?).await?,
    ];
    let payload = vec![1; 65528];
    for n in 0..240 {
        let mut peer = connect_client(&url, None, stalled[n % 2].id()).await?;
        for _ in 0..8 {
            if peer.send(peer.client_id(), &payload).await.is_err() {
                break;
            }
        }
        drop(peer);
        if n % 10 == 9 {
            client.send(client.client_id(), b"live").await?;
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(2), honest.recv())
                    .await??
                    .1,
                b"live"
            );
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_control_traffic_preserves_record_allowance() -> anyhow::Result<()> {
    let clock = hold_time_during_io();
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let (mut client, _) = connect_async(&url).await?;
    let mut hello = vec![0];
    hello.extend(daemon.id().bytes());
    client.send(Message::binary(hello)).await?;
    let mut record = client.next().await.unwrap()?.into_data().to_vec();
    for _ in 0..6 {
        for _ in 0..190 {
            client.send(Message::Pong(vec![0; 125].into())).await?;
        }
        client.send(Message::Ping(vec![1].into())).await?;
        assert!(matches!(
            client.next().await.transpose()?,
            Some(Message::Pong(_))
        ));
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
    }
    record.resize(65544, 42);
    client.send(Message::binary(record)).await?;
    assert_eq!(daemon.recv().await?.1.len(), 65536);
    clock.abort();
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn accepted_socket_inherits_bounded_buffers() -> anyhow::Result<()> {
    let listener = zaino_relay::bind("127.0.0.1:0".parse()?)?;
    let _peer = tokio::net::TcpStream::connect(listener.local_addr()?).await?;
    #[expect(
        clippy::disallowed_methods,
        reason = "The test accepts exactly one local socket."
    )]
    let (stream, _) = listener.accept().await?;
    let socket = tokio::net::TcpSocket::from_std_stream(stream.into_std()?);
    for bytes in [socket.send_buffer_size()?, socket.recv_buffer_size()?] {
        assert!((1..=256 * 1024).contains(&bytes), "{bytes}");
    }
    Ok(())
}

#[tokio::test]
async fn reconnects_preserve_upload_slots_on_a_blocked_daemon() -> anyhow::Result<()> {
    use zaino_protocol::relay::Event;
    let url = server(None)?;
    let mut daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let mut honest = connect_client(&url, None, daemon.id()).await?;
    let mut stalled = connect_client(&url, None, daemon.id()).await?;
    for _ in 0..120 {
        stalled.send(stalled.client_id(), &vec![42; 65536]).await?;
    }
    for _ in 0..90 {
        let mut peer = connect_client(&url, None, daemon.id()).await?;
        for _ in 0..120 {
            peer.send(peer.client_id(), b"x").await?;
        }
    }
    let mut fresh = connect_client(&url, None, daemon.id()).await?;
    for client in [&mut honest, &mut fresh] {
        client.send(client.client_id(), b"one").await?;
        client.send(client.client_id(), b"two").await?;
    }
    let mut received = std::collections::HashMap::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while received.len() < 2
            || received
                .values()
                .any(|items: &Vec<Vec<u8>>| items.len() < 2)
        {
            if let Event::Record(id, record) = daemon.recv_event().await?
                && (id == honest.client_id() || id == fresh.client_id())
            {
                received.entry(id).or_default().push(record);
            }
        }
        anyhow::Ok(())
    })
    .await??;
    for records in received.values() {
        assert_eq!(records, &[b"one", b"two"]);
    }
    Ok(())
}
