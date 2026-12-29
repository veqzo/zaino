use super::{Duration, Keys};
use anyhow::{Result, bail};
use std::{
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};
use zaino_relay::{DaemonId, Pairing};

const REQUEST: &str = "relay-pair.request";

pub(crate) fn pair(dir: &Path, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let lock = crate::lock_file::open_lock_file(&dir.join("relay-pair.lock"))?;
    lock.try_lock()?;
    let nonce = getrandom::u64()?;
    let response = dir.join(format!("relay-pair-{nonce}"));
    let request = dir.join(REQUEST);
    super::keys::save(&request, &nonce.to_be_bytes())?;
    let started = tokio::time::Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        if response.try_exists()? {
            let uri = std::fs::read_to_string(&response)?;
            std::fs::remove_file(response)?;
            writeln!(out, "{uri}")?;
            use qrcode::render::unicode::Dense1x2;
            let qr = qrcode::QrCode::new(&uri)?
                .render::<Dense1x2>()
                .dark_color(Dense1x2::Light)
                .light_color(Dense1x2::Dark)
                .build();
            writeln!(err, "{qr}")?;
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(std::fs::remove_file(request));
    bail!("no response from Relay-enabled Daemon")
}

pub(super) async fn respond(dir: &Path, keys: Arc<Mutex<Keys>>, url: &str, id: DaemonId) {
    if process_request(dir, keys, url, id).await.is_err() {
        tracing::warn!("Relay pairing request failed");
    }
}

async fn process_request(
    dir: &Path,
    keys: Arc<Mutex<Keys>>,
    url: &str,
    id: DaemonId,
) -> Result<()> {
    let request = dir.join(REQUEST);
    let bytes = match tokio::fs::read(&request).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    tokio::fs::remove_file(request).await?;
    let nonce = u64::from_be_bytes(bytes.as_slice().try_into()?);
    let response = dir.join(format!("relay-pair-{nonce}"));
    let relay_url = url.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut keys = keys
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
        let pairing = Pairing {
            relay_url,
            daemon_id: id,
            daemon_pubkey: keys.public(),
            one_time_secret: keys.issue()?,
        };
        super::keys::save(&response, pairing.uri()?.as_bytes())
    })
    .await?
}
