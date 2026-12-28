use super::*;
use zaino_protocol::ClientName;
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
