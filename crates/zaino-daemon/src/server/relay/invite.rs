use super::Duration;
use anyhow::{Result, bail};
use qrcode::render::unicode::Dense1x2;
use std::{io::Write, path::Path};
use zaino_protocol::relay::RelayAction;
use zaino_relay::{DaemonId, Pairing};

const REQUEST: &str = "relay-pair.request";

pub(crate) fn pair(dir: &Path, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let uri =
        request(dir, RelayAction::Pair)?.ok_or_else(|| anyhow::anyhow!("missing invitation"))?;
    writeln!(out, "{uri}")?;
    let qr = qrcode::QrCode::new(&uri)?
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .build();
    writeln!(err, "{qr}")?;
    Ok(())
}

pub(crate) fn request(dir: &Path, action: RelayAction) -> Result<Option<String>> {
    let lock = crate::lock_file::open_lock_file(&dir.join("relay-pair.lock"))?;
    lock.try_lock()?;
    let nonce = getrandom::u64()?;
    let response = dir.join(format!("relay-pair-{nonce}"));
    let request = dir.join(REQUEST);
    super::keys::save(&request, &serde_json::to_vec(&(nonce, action))?)?;
    let started = tokio::time::Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        if response.try_exists()? {
            let uri = std::fs::read_to_string(&response)?;
            std::fs::remove_file(response)?;
            return serde_json::from_str::<Result<Option<String>, String>>(&uri)?
                .map_err(anyhow::Error::msg);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(std::fs::remove_file(request));
    bail!("no response from Relay-enabled Daemon")
}

pub(super) async fn respond(
    dir: &Path,
    transport: &super::Transport,
    connected: Option<(DaemonId, super::Outbound)>,
) {
    if process_request(dir, transport, connected).await.is_err() {
        tracing::warn!("Relay pairing request failed");
    }
}

fn clean_responses(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str()
            && let Some(nonce) = name.strip_prefix("relay-pair-")
            && nonce.parse::<u64>().is_ok_and(|n| n.to_string() == nonce)
            && entry.file_type()?.is_file()
        {
            // The CLI uses try_lock. Idle scans must not compete with new requests.
            let lock = crate::lock_file::open_lock_file(&dir.join("relay-pair.lock"))?;
            if lock.try_lock().is_err() {
                return Ok(());
            }
            match std::fs::remove_file(entry.path()) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
    }
    Ok(())
}

async fn process_request(
    dir: &Path,
    transport: &super::Transport,
    connected: Option<(DaemonId, super::Outbound)>,
) -> Result<()> {
    let request = dir.join(REQUEST);
    let root = dir.to_owned();
    tokio::task::spawn_blocking(move || clean_responses(&root)).await??;
    let bytes = match tokio::fs::read(&request).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    tokio::fs::remove_file(request).await?;
    let (nonce, action): (u64, RelayAction) = serde_json::from_slice(&bytes)?;
    let response = dir.join(format!("relay-pair-{nonce}"));
    let relay_url = transport.url.clone();
    let keys = transport.keys.clone();
    let (id, out) = connected.unzip();
    let result = match action {
        RelayAction::List => Ok(None),
        RelayAction::Revoke { client } => transport
            .gate
            .revoke(keys, client, out)
            .await
            .map(|()| None),
        RelayAction::Pair => {
            tokio::task::spawn_blocking(move || {
                let mut keys = keys
                    .lock()
                    .map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
                let pairing = Pairing {
                    relay_url,
                    daemon_id: id.ok_or_else(|| anyhow::anyhow!("Relay disconnected"))?,
                    daemon_pubkey: keys.public(),
                    one_time_secret: keys.issue()?,
                };
                anyhow::Ok(Some(pairing.uri()?))
            })
            .await?
        }
    }
    .map_err(|e| e.to_string());
    tokio::task::spawn_blocking(move || super::keys::save(&response, &serde_json::to_vec(&result)?))
        .await?
}

pub(super) async fn confirm(
    out: Option<super::Outbound>,
    ids: Vec<super::ClientId>,
    deadline: tokio::time::Instant,
) -> Result<()> {
    let Some(out) = out else {
        bail!("key revoked but Relay disconnected")
    };
    let (done, receipt) = tokio::sync::oneshot::channel();
    match tokio::time::timeout_at(deadline, async {
        out.send(super::Write::Revoke(ids, done)).await.ok()?;
        receipt.await.ok()
    })
    .await
    {
        Ok(Some(())) => Ok(()),
        Ok(None) => bail!("key revoked but Relay disconnected before confirmation"),
        Err(_) => bail!("key revoked but Relay confirmation timed out"),
    }
}
