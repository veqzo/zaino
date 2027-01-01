use super::*;
use zaino_protocol::ClientName;

#[tokio::test]
async fn relay_busy_client_receives_maximum_frame_in_order() -> Result<()> {
    let daemon = noise::generate_keypair()?;
    let client = noise::generate_keypair()?;
    let (client, hello) = noise::Client::start(&client.private, &daemon.public)?;
    let mut server = noise::Daemon::new(&daemon.private)?;
    let (mut client, finish) = client.finish(&server.hello(&hello)?, None)?;
    let mut server = server.accept(&finish, |_, _| true)?;
    let (tx, mut rx) = mpsc::channel(LIMIT);
    let mut routes = Routes::from([(1, tx)]);
    let small = Frame::encode("ping", "ping")?;
    let large = Frame::encode(
        &"a".repeat(zaino_protocol::MAX_FRAME_SIZE_BYTES - 2),
        "upload",
    )?;
    let frames = [&small, &large, &small];
    for frame in frames {
        for record in client.send(frame)? {
            route(&mut routes, 1, record).map_err(|_| anyhow::anyhow!("valid burst refused"))?;
        }
    }
    drop(routes);
    for frame in frames {
        loop {
            let record = rx.recv().await.context("missing record")?;
            if let Some(bytes) = server.receive(&record)? {
                assert!(bytes == frame.as_bytes());
                break;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn relay_overflow_closes_only_full_route_after_drain() -> Result<()> {
    let (a, mut rx) = mpsc::channel(LIMIT);
    let (b, mut other) = mpsc::channel(LIMIT);
    let mut routes = Routes::from([(1, a), (2, b)]);
    for n in 0..LIMIT {
        route(&mut routes, 1, n.to_be_bytes().to_vec())?;
    }
    assert!(
        matches!(route(&mut routes,1,vec![42]),Err(mpsc::error::TrySendError::Full(record)) if record==[42])
    );
    route(&mut routes, 2, vec![7])?;
    assert_eq!(other.try_recv()?, [7]);
    for n in 0..LIMIT {
        assert_eq!(rx.try_recv()?, n.to_be_bytes());
    }
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    ));
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn bearer_expires_and_burns() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut keys = Keys::load(dir.path())?;
    let s = keys.issue()?;
    assert!(!keys.authorize(&[1; 32], None)?);
    tokio::time::advance(Duration::from_secs(300)).await;
    assert!(!keys.authorize(&[1; 32], Some(&s))?);
    let s = keys.issue()?;
    assert!(keys.authorize(&[1; 32], Some(&s))?);
    assert!(!keys.authorize(&[2; 32], Some(&s))?);
    let unused = keys.issue()?;
    let mut restarted = Keys::load(dir.path())?;
    assert_eq!(keys.public(), restarted.public());
    #[cfg(unix)]
    for name in ["relay_identity.json", "paired_clients.json"] {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(dir.path().join(name))?.permissions();
        assert_eq!(permissions.mode() & 0o777, 0o600);
    }
    assert!(restarted.authorize(&[1; 32], None)?);
    assert!(!restarted.authorize(&[2; 32], Some(&unused))?);
    Ok(())
}

#[test]
fn damaged_files_stop_startup() -> anyhow::Result<()> {
    for name in ["relay_identity.json", "paired_clients.json"] {
        let dir = tempfile::tempdir()?;
        Keys::load(dir.path())?;
        let path = dir.path().join(name);
        std::fs::write(&path, b"broken")?;
        assert!(Keys::load(dir.path()).is_err());
        assert_eq!(std::fs::read(path)?, b"broken");
    }
    Ok(())
}
#[tokio::test]
async fn queue_refuses_only_overflow() -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::channel(LIMIT);
    for n in 0..LIMIT {
        enqueue(&tx, n)?;
    }
    assert!(matches!(
        enqueue(&tx, LIMIT),
        Err(mpsc::error::TrySendError::Full(LIMIT))
    ));
    for n in 0..LIMIT {
        assert_eq!(rx.recv().await, Some(n));
    }
    Ok(())
}
#[test]
fn control_and_direction_marks_are_removed() {
    assert_eq!(ClientName::new(&"é".repeat(65)).as_str(), "é".repeat(64));
    assert_eq!(
        ClientName::new("one\n\u{202e}two\u{2069}").as_str(),
        "onetwo"
    );
}

#[tokio::test(start_paused = true)]
async fn relay_recovers_two_clients_after_sleep_and_restarts() -> Result<()> {
    use crate::server::{ServeConfig, start_server, test_paths};
    use tokio::net::TcpListener;
    let dir = tempfile::tempdir()?;
    let paths = test_paths(dir.path())?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let url = format!("ws://{addr}");
    drop(listener);
    let start = || async {
        let server = start_server(ServeConfig {
            paths: paths.clone(),
            bind_addr: "127.0.0.1:0".parse()?,
            env_role: None,
            shutdown: tokio_util::sync::CancellationToken::new(),
        })
        .await?;
        let mut jobs = tokio::task::JoinSet::new();
        spawn_at(&server.relay_state, &mut jobs, Some(url.clone().into()));
        anyhow::Ok((server, jobs))
    };
    let (server, mut jobs) = start().await?;
    let clock = tokio::spawn(async {
        loop {
            if tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2)))
                .await
                .is_err()
            {
                break;
            }
            tokio::time::advance(Duration::from_millis(20)).await;
        }
    });
    let pause = |secs| tokio::time::sleep(Duration::from_secs(secs));
    pause(4).await;
    assert!(jobs.try_join_next().is_none());
    let serve = || async {
        anyhow::Ok(tokio::spawn(zaino_relay::serve(
            TcpListener::bind(addr).await?,
            None,
        )))
    };
    let relay = serve().await?;

    let invite = || async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let data = paths.data_dir().to_owned();
            let reply = tokio::task::spawn_blocking(move || {
                request(&data, zaino_protocol::relay::RelayAction::Pair)
            })
            .await?;
            match reply {
                Ok(uri) => {
                    return anyhow::Ok(zaino_relay::Pairing::parse(
                        &uri.context("missing invitation")?,
                    )?);
                }
                Err(error)
                    if error.to_string().contains("Relay disconnected")
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
    };
    let a = noise::generate_keypair()?;
    let b = noise::generate_keypair()?;
    let first = invite().await?;
    let open = |key: Vec<u8>, secret: Option<[u8; 32]>| {
        let pair = &first;
        async move {
            zaino_relay::open(
                &pair.relay_url,
                None,
                pair.daemon_id,
                &pair.daemon_pubkey,
                &key,
                secret.as_ref(),
            )
            .await
        }
    };
    let alice = open(a.private.clone(), Some(first.one_time_secret)).await?;
    let alice_id = list(paths.data_dir())?.pop().context("missing Alice")?.id;
    let mut bob = open(b.private.clone(), Some(invite().await?.one_time_secret)).await?;
    assert_eq!(server.connection_ids().len(), 2);
    drop(alice);
    pause(1).await;
    assert_eq!(server.connection_ids().len(), 1);
    initialize(&mut bob).await?;
    relay.abort();
    assert!(relay.await.is_err());
    tokio::time::advance(Duration::from_secs(3600)).await;
    expect_closed(&mut bob).await?;
    pause(5).await;
    assert!(open(a.private.clone(), None).await.is_err());
    let relay = serve().await?;
    pause(32).await;
    let mut silent = Vec::new();
    for _ in 0..32 {
        silent.push(zaino_relay::connect_client(&url, None, first.daemon_id).await?);
    }
    let mut alice = open(a.private.clone(), None)
        .await
        .context("Alice after silent handshakes")?;
    drop(silent);
    let mut bob = open(b.private.clone(), None)
        .await
        .context("Bob after silent disconnects")?;
    initialize(&mut alice).await?;
    let data = paths.data_dir().to_owned();
    assert_eq!(list(&data)?.len(), 2);
    tokio::task::spawn_blocking(move || {
        request(
            &data,
            zaino_protocol::relay::RelayAction::Revoke { client: alice_id },
        )
    })
    .await??;
    expect_closed(&mut alice).await?;
    assert_eq!(server.connection_ids().len(), 1);
    initialize(&mut bob).await?;
    assert_eq!(list(paths.data_dir())?.len(), 1);
    assert!(open(a.private.clone(), None).await.is_err());
    let mut alice = open(a.private.clone(), Some(invite().await?.one_time_secret)).await?;
    initialize(&mut alice).await?;
    server.shutdown().await;
    jobs.join_next().await.context("missing transport")??;
    expect_closed(&mut alice).await?;
    expect_closed(&mut bob).await?;
    let (server, _jobs) = start().await?;
    // An invitation requires a registered Daemon. The paused clock can outrun key loading.
    assert!(invite().await?.daemon_id == first.daemon_id);
    let mut alice = open(a.private, None)
        .await
        .context("Alice after Daemon restart")?;
    let mut bob = open(b.private, None)
        .await
        .context("Bob after Daemon restart")?;
    initialize(&mut alice).await?;
    initialize(&mut bob).await?;
    server.shutdown().await;
    relay.abort();
    clock.abort();
    Ok(())
}

async fn expect_closed(client: &mut zaino_relay::Client) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match tokio::time::timeout_at(deadline, client.receive()).await? {
            Ok(bytes) => {
                let frame: serde_json::Value = serde_json::from_slice(&bytes)?;
                if frame["method"] == "usage.changed" && frame["id"].is_null() {
                    continue;
                }
                anyhow::bail!(
                    "expected closed Relay connection, received method {} id {}",
                    frame["method"],
                    frame["id"]
                );
            }
            Err(_) => return Ok(()),
        }
    }
}

async fn initialize(client: &mut zaino_relay::Client) -> Result<()> {
    use zaino_protocol::{METHOD_INITIALIZE, PROTOCOL_VERSION};
    let frame = Frame::encode(
        &serde_json::json!({"jsonrpc":"2.0","id":1,"method":METHOD_INITIALIZE,"params":{"protocol_version":PROTOCOL_VERSION,"nonce":([42_u8;32]),"client_name":"test","client_version":"1","capabilities":{"live_notifications":true}}}),
        METHOD_INITIALIZE,
    )?;
    client.send(&frame).await?;
    let reply: serde_json::Value = serde_json::from_slice(&client.receive().await?)?;
    assert!(reply.get("result").is_some());
    Ok(())
}

#[test]
fn revoke_invalidates_unused_invitation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut keys = Keys::load(dir.path())?;
    let secret = keys.issue()?;
    assert!(keys.authorize(&[3; 32], Some(&secret))?);
    let next = keys.issue()?;
    keys.revoke(&list(dir.path())?[0].id)?;
    assert!(!keys.authorize(&[3; 32], Some(&next))?);
    Ok(())
}

#[tokio::test]
async fn refused_reconnect_tells_client_to_pair_again() -> Result<()> {
    use crate::server::{ServeConfig, start_server, test_paths};
    let dir = tempfile::tempdir()?;
    let server = start_server(ServeConfig {
        paths: test_paths(dir.path())?,
        bind_addr: "127.0.0.1:0".parse()?,
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await?;
    let listener = zaino_relay::bind("127.0.0.1:0".parse()?)?;
    let url = format!("ws://{}", listener.local_addr()?);
    let transport = start(dir.path(), Some(url.clone().into()))
        .await?
        .context("Relay disabled")?;
    let relay = tokio::spawn(zaino_relay::serve(listener, transport.token.clone()));
    let token = transport.token.as_deref();
    let daemon = connect_daemon(&url, token, &identity(&transport.registration)?).await?;
    let id = daemon.id();
    let pin = transport.keys.lock().unwrap().public();
    let key = noise::generate_keypair()?;
    let (connected, _) = tokio::sync::watch::channel(None);
    let error = tokio::select! {
        _ = transport.session(daemon, server.relay_state.clone(), &connected) => anyhow::bail!("Daemon disconnected"),
        result = zaino_relay::open(&url, token, id, &pin, &key.private, None) => result.err().context("unexpected access")?,
    };
    relay.abort();
    assert_eq!(error.to_string(), "Daemon refused this Client. Pair again.");
    Ok(())
}

#[test]
fn revoke_blocks_reconnect_on_persistence_failure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut keys = Keys::load(dir.path())?;
    let secret = keys.issue()?;
    assert!(keys.authorize(&[3; 32], Some(&secret))?);
    let active = keys.connection([3; 32], &CancellationToken::new());
    let id = list(dir.path())?[0].id.clone();
    let file = dir.path().join("paired_clients.json");
    std::fs::write(&file, b"broken")?;
    assert!(keys.revoke(&id).is_err());
    assert!(active.is_cancelled());
    assert!(!keys.authorize(&[3; 32], None)?);
    assert_eq!(std::fs::read(file)?, b"broken");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn pairing_commit_survives_deadline_and_eviction() -> Result<()> {
    use crate::server::{ServeConfig, start_server, test_paths};
    let dir = tempfile::tempdir()?;
    let server = start_server(ServeConfig {
        paths: test_paths(dir.path())?,
        bind_addr: "127.0.0.1:0".parse()?,
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await?;
    let mut keys = Keys::load(dir.path())?;
    let secret = keys.issue()?;
    let private = keys.private();
    let client = noise::generate_keypair()?;
    let (client, hello) = noise::Client::start(&client.private, &keys.public())?;
    let keys = Arc::new(Mutex::new(keys));
    let (input, rx) = mpsc::channel(1);
    let (out, mut output) = mpsc::channel(2);
    let (evict, eviction) = tokio::sync::oneshot::channel();
    let peer = Peer { id: 1, rx, out };
    let task = tokio::spawn(peer.run(private, keys.clone(), server.relay_state.clone(), eviction));
    input.send(hello).await?;
    let Some(Write::Control(1, reply)) = next_write(&mut output).await else {
        anyhow::bail!("missing Noise reply")
    };
    let (mut channel, finish) = client.finish(&reply, Some(&secret))?;
    let (ready, locked) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let blocker = tokio::task::spawn_blocking(move || {
        let _guard = keys.lock().unwrap();
        ready.send(()).unwrap();
        wait.recv().unwrap();
    });
    locked.await?;
    input.send(finish).await?;
    drop(input.reserve().await?);
    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::task::yield_now().await;
    let protected = evict.send(()).is_err();
    release.send(())?;
    blocker.await?;
    let Some(Write::Record(1, confirmation, _, "confirmation")) = next_write(&mut output).await
    else {
        anyhow::bail!("missing decision")
    };
    channel.verify_confirmation(&confirmation)?;
    assert!(protected);
    drop(input);
    task.await?;
    server.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn revocation_discards_queued_and_blocked_records() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut keys = Keys::load(dir.path())?;
    let secret = keys.issue()?;
    assert!(keys.authorize(&[3; 32], Some(&secret))?);
    let stop = keys.connection([3; 32], &CancellationToken::new());
    let (out, mut writes) = mpsc::channel(1);
    let (_, rx) = mpsc::channel(1);
    let peer = Peer { id: 1, rx, out };
    assert!(peer.send_record(vec![1], &stop, "notification").await);
    let mut blocked = Box::pin(peer.send_record(vec![2], &stop, "notification"));
    assert!(futures_util::poll!(&mut blocked).is_pending());
    keys.revoke(&list(dir.path())?[0].id)?;
    assert!(!blocked.await);
    drop(peer);
    assert!(next_write(&mut writes).await.is_none());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn revoke_waits_for_blocked_transport_and_relay_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut keys = Keys::load(dir.path())?;
    let secret = keys.issue()?;
    assert!(keys.authorize(&[3; 32], Some(&secret))?);
    let stop = keys.connection([3; 32], &CancellationToken::new());
    keys.routes.lock().unwrap().insert(
        7,
        ClientRoute {
            key: Some([3; 32]),
            ..ClientRoute::default()
        },
    );
    let (out, mut writes) = mpsc::channel(2);
    let (_, rx) = mpsc::channel(1);
    let peer = Peer {
        id: 7,
        rx,
        out: out.clone(),
    };
    let gate = WriteGate::default();
    let (release, blocked) = tokio::sync::oneshot::channel();
    let mut write = Box::pin(gate.send(7, "noise", Some(&stop), async {
        blocked.await.unwrap();
        Ok(())
    }));
    assert!(futures_util::poll!(&mut write).is_pending());
    assert!(peer.send_record(vec![2], &stop, "notification").await);
    let client = list(dir.path())?[0].id.clone();
    let mut revoke = Box::pin(gate.revoke(Arc::new(Mutex::new(keys)), client, Some(out)));
    assert!(futures_util::poll!(&mut revoke).is_pending());
    assert!(!stop.is_cancelled());
    release.send(()).unwrap();
    write.await?;
    let task = async {
        stop.cancelled().await;
        let Some(Write::Revoke(ids, done)) = next_write(&mut writes).await else {
            anyhow::bail!("queued record escaped")
        };
        assert_eq!(ids, [7]);
        anyhow::Ok(done)
    };
    let done = tokio::select! {
        result=&mut revoke => anyhow::bail!("early acknowledgment: {result:?}"),
        result=task=>result?,
    };
    assert!(futures_util::poll!(&mut revoke).is_pending());
    let mut receipts = Receipts(vec![(vec![7], done)]);
    receipts.confirm(8);
    assert!(futures_util::poll!(&mut revoke).is_pending());
    receipts.confirm(7);
    revoke.await?;
    gate.send(7, "noise", Some(&stop), async {
        Err(zaino_relay::Error::Protocol("write after acknowledgment"))
    })
    .await?;
    assert!(!peer.send_record(vec![0], &stop, "close").await);
    drop(peer);
    assert!(next_write(&mut writes).await.is_none());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn missing_relay_receipt_never_restores_a_revoked_key() -> Result<()> {
    for online in [false, true] {
        let dir = tempfile::tempdir()?;
        let mut keys = Keys::load(dir.path())?;
        let secret = keys.issue()?;
        assert!(keys.authorize(&[3; 32], Some(&secret))?);
        let id = list(dir.path())?[0].id.clone();
        let (out, _held) = mpsc::channel(1);
        let error = WriteGate::default()
            .revoke(Arc::new(Mutex::new(keys)), id, online.then_some(out))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(if online { "timed out" } else { "disconnected" })
        );
        assert!(list(dir.path())?.is_empty());
        assert!(!Keys::load(dir.path())?.authorize(&[3; 32], None)?);
    }
    Ok(())
}
