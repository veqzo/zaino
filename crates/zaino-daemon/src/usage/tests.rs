use std::cell::Cell;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;

use super::*;
use crate::paths::PathOverrides;

const TOKEN: &str = "synthetic-usage-guard-value";

fn reader() -> &'static HttpUsageReader {
    Harness::ALL
        .into_iter()
        .find_map(|harness| match harness.usage_reader() {
            UsageReader::Http(reader) => Some(reader),
            UsageReader::Command(_) => None,
        })
        .unwrap()
}

fn account_reader() -> &'static AccountReader {
    Harness::ALL
        .into_iter()
        .find_map(Harness::account_reader)
        .unwrap()
}

fn manager(home: &Path) -> anyhow::Result<UsageManager> {
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.to_owned()),
        config_dir: Some(home.join("config")),
        ..PathOverrides::default()
    })?;
    std::fs::create_dir(paths.config_dir())?;
    std::fs::write(
        paths.env_file_path(),
        format!("{}={TOKEN}\n", reader().token_var),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            paths.env_file_path(),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    Ok(UsageManager::new(paths, crate::notify::Notifier::default()))
}

async fn authorization(socket: &TcpListener) -> anyhow::Result<(tokio::net::TcpStream, bool)> {
    let (stream, _) = socket.accept().await?;
    let mut stream = BufReader::new(stream);
    let mut authorized = false;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 || line.trim().is_empty() {
            return Ok((stream.into_inner(), authorized));
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
            && value.trim().strip_prefix("Bearer ") == Some(TOKEN)
        {
            authorized = true;
        }
    }
}

async fn refuses_base(base: &str) -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let mut manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let address = socket.local_addr()?;
    // Resolve both host names locally so removing the guard can only hit this fake.
    manager.http = Some(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("usage.invalid", address)
            .resolve("localhost", address)
            .timeout(Duration::from_secs(3))
            .build()?,
    );
    let base = base.replace("PORT", &address.port().to_string());
    tokio::select! {
        biased;
        request = authorization(&socket) => {
            let (_, bearer) = request?;
            assert!(!bearer, "sent a Bearer header to a rejected base URL");
            anyhow::bail!("connected to a rejected base URL");
        }
        result = manager.read_http(reader(), &base) => assert!(result.is_none()),
    }
    Ok(())
}

#[tokio::test]
async fn refuses_plaintext_non_loopback() -> anyhow::Result<()> {
    refuses_base("http://usage.invalid:PORT").await
}

#[tokio::test]
async fn refuses_plaintext_localhost() -> anyhow::Result<()> {
    refuses_base("http://localhost:PORT").await
}

#[tokio::test]
async fn refuses_base_username() -> anyhow::Result<()> {
    refuses_base("http://synthetic@127.0.0.1:PORT").await
}

#[tokio::test]
async fn refuses_base_password() -> anyhow::Result<()> {
    refuses_base("http://:synthetic@127.0.0.1:PORT").await
}

#[tokio::test]
async fn refuses_base_query() -> anyhow::Result<()> {
    refuses_base("http://127.0.0.1:PORT?test=1").await
}

#[tokio::test]
async fn refuses_base_fragment() -> anyhow::Result<()> {
    refuses_base("http://127.0.0.1:PORT#test").await
}

#[tokio::test]
async fn does_not_follow_usage_redirect() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", socket.local_addr()?);
    let read = manager.read_http(reader(), &base);
    let redirected = Cell::new(false);
    let serve = async {
        let (mut stream, bearer) = authorization(&socket).await?;
        assert!(
            bearer,
            "expected the synthetic Bearer header on the first request"
        );
        // A same-origin redirect would retain the Authorization header.
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        redirected.set(true);
        let (_, bearer) = authorization(&socket).await?;
        assert!(!bearer, "forwarded the Bearer header after a redirect");
        anyhow::bail!("followed the redirect");
    };
    tokio::select! {
        biased;
        result = serve => result,
        result = read => {
            assert!(redirected.get(), "the fake did not send the 302");
            assert!(result.is_none());
            Ok(())
        }
    }
}

#[tokio::test]
async fn refuses_account_plaintext_non_loopback() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let mut manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let address = socket.local_addr()?;
    manager.http = Some(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("usage.invalid", address)
            .timeout(Duration::from_secs(3))
            .build()?,
    );
    let base = format!("http://usage.invalid:{}", address.port());
    let (auth, _) = manager
        .load_bearer_token(account_reader().token_var)
        .await
        .unwrap();
    tokio::select! {
        biased;
        request = authorization(&socket) => {
            let (_, bearer) = request?;
            assert!(!bearer, "sent a Bearer header to a rejected account base URL");
            anyhow::bail!("connected to a rejected account base URL");
        }
        result = manager.read_account_with_auth(account_reader(), &base, auth) => {
            assert!(result.is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn limit_observation_uses_the_limit_event_time() -> anyhow::Result<()> {
    use anyhow::Context as _;
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let harness = Harness::ALL
        .into_iter()
        .find(|harness| matches!(harness.usage_reader(), UsageReader::Command(_)))
        .context("missing command harness")?;
    let failure = harness
        .turn_failure("⚠ Individual quota reached. Resets in 1h.")
        .context("missing limit notice")?;
    let zaino_harness::TurnFailure::Limited(limit) = failure else {
        anyhow::bail!("expected a limited turn");
    };
    // A delayed observation must not move the reset away from the event time.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    manager.observe_limit(harness, limit).await;
    let result = manager.get().await;
    let snapshot = result
        .harnesses
        .get(harness.as_str())
        .context("missing command snapshot")?;
    let observed = snapshot
        .observed_at_epoch_ms
        .context("missing observation")?
        / 1000;
    let reset = snapshot.resets_at_epoch_seconds.context("missing reset")?;
    assert!(
        reset.abs_diff(observed + 3600) <= 1,
        "reset {reset} and observation {observed} must come from the same event"
    );
    Ok(())
}

#[tokio::test]
async fn does_not_follow_account_redirect() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", socket.local_addr()?);
    let (auth, _) = manager
        .load_bearer_token(account_reader().token_var)
        .await
        .unwrap();
    let read = manager.read_account_with_auth(account_reader(), &base, auth);
    let redirected = Cell::new(false);
    let serve = async {
        let (mut stream, bearer) = authorization(&socket).await?;
        assert!(
            bearer,
            "expected the synthetic Bearer header on the first account request"
        );
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        redirected.set(true);
        let (_, bearer) = authorization(&socket).await?;
        assert!(
            !bearer,
            "forwarded the Bearer header after an account redirect"
        );
        anyhow::bail!("followed the account redirect");
    };
    tokio::select! {
        biased;
        result = serve => result,
        result = read => {
            assert!(redirected.get(), "the fake did not send the 302");
            assert!(result.is_none());
            Ok(())
        }
    }
}
