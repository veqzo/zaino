use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{fs, path::Path};
use zaino_protocol::noise;
use zaino_relay::{DaemonId, Pairing};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    pub(crate) id: String,
    relay_url: String,
    daemon_pubkey: [u8; 32],
}

pub(crate) struct Invitation {
    pub(crate) secret: [u8; 32],
    pub(crate) token: String,
}

fn decode(text: &str) -> Result<[u8; 32]> {
    Ok(URL_SAFE_NO_PAD.decode(text.trim())?.as_slice().try_into()?)
}

pub(crate) fn parse(fields: &[String; 5]) -> Result<(Target, Invitation)> {
    let [address, id, pin, secret, token] = fields;
    let address = address.trim();
    let pair = if address.starts_with("zaino:") {
        Pairing::parse(address)?
    } else {
        zaino_relay::validate_url(address)?;
        Pairing {
            relay_url: address.into(),
            daemon_id: DaemonId::from_public_key(decode(id)?),
            daemon_pubkey: decode(pin)?,
            one_time_secret: decode(secret)?,
        }
    };
    Ok((
        Target {
            id: format!("relay:{}", URL_SAFE_NO_PAD.encode(pair.daemon_id.bytes())),
            relay_url: pair.relay_url,
            daemon_pubkey: pair.daemon_pubkey,
        },
        Invitation {
            secret: pair.one_time_secret,
            token: token.clone(),
        },
    ))
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    zaino_config::write_bytes_atomic_nofollow(
        path,
        bytes,
        zaino_config::FilePermissions::UserOnly,
        &super::ClientClock,
    )?;
    Ok(())
}

fn private_key(path: &Path) -> Result<[u8; 32]> {
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(meta.is_file(), "Invalid Client key file"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let key = noise::generate_keypair()?.private;
            let checksum = Sha256::digest(&key);
            save(path, &[key.as_slice(), checksum.as_slice()].concat())?;
        }
        Err(err) => return Err(err.into()),
    }
    let bytes = fs::read(path)?;
    ensure!(
        bytes.len() == 64 && Sha256::digest(&bytes[..32]).as_slice() == &bytes[32..],
        "Damaged Client key"
    );
    Ok(bytes[..32].try_into()?)
}

impl Target {
    pub(crate) async fn open(self, invitation: Option<Invitation>) -> Result<zaino_relay::Client> {
        let id = DaemonId::from_public_key(decode(
            self.id.strip_prefix("relay:").context("Invalid Relay ID")?,
        )?);
        let token_name =
            URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{}:{}", self.id, self.relay_url)));
        let pairing = invitation.is_some();
        let (key, path, saved) = tokio::task::spawn_blocking(move || -> Result<_> {
            let dir = super::client_settings_path()?.with_file_name("relay");
            fs::create_dir_all(&dir)?;
            let key = private_key(&dir.join("client.key"))?;
            let path = dir.join(token_name);
            let saved = if pairing {
                String::new()
            } else {
                fs::read_to_string(&path)?
            };
            Ok((key, path, saved))
        })
        .await?
        .context("Cannot read Relay credentials. Check the Client key and token files.")?;
        let token = invitation
            .as_ref()
            .map_or(saved.as_str(), |i| i.token.as_str());
        let client = zaino_relay::open(
            &self.relay_url,
            (!token.is_empty()).then_some(token),
            id,
            &self.daemon_pubkey,
            &key,
            invitation.as_ref().map(|i| &i.secret),
        )
        .await?;
        if let Some(invitation) = invitation {
            tokio::task::spawn_blocking(move || save(&path, invitation.token.as_bytes()))
                .await?
                .context("Cannot save Relay token.")?;
        }
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn relay_key_survives_restart_and_damage_stops_connection() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("key");
        let first = super::private_key(&path)?;
        // Do not print key bytes on assertion failure.
        assert!(first.eq(&super::private_key(&path)?));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path)?.permissions().mode() & 0o777,
                0o600
            );
        }
        let mut bytes = std::fs::read(&path)?;
        bytes[8] ^= 1;
        std::fs::write(&path, &bytes)?;
        assert!(super::private_key(&path).is_err());
        assert!(std::fs::read(&path)?.eq(&bytes));
        Ok(())
    }
}
