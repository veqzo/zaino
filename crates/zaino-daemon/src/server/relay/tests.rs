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
    assert_eq!(
        ClientName::new("one\n\u{202e}two\u{2069}").as_str(),
        "onetwo"
    );
}
