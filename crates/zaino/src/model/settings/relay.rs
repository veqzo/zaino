use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{fs, path::Path};
use zaino_protocol::noise;
use zaino_relay::{DaemonId, Pairing};

#[derive(Clone, Default)]
struct PendingToken(std::sync::Arc<std::sync::Mutex<Option<String>>>);

impl std::fmt::Debug for PendingToken {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("[redacted]")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Target {
    pub(crate) id: String,
    relay_url: String,
    daemon_pubkey: [u8; 32],
    #[serde(skip)]
    pending: PendingToken,
}

impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.relay_url == other.relay_url
            && self.daemon_pubkey == other.daemon_pubkey
    }
}
impl Eq for Target {}

/// Optional "Open in editor" targets stored on a Relay Daemon entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EditorSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ssh_destination: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) editor_url_template: Option<String>,
}

const INVALID_URL_TEMPLATE: &str =
    "Use an http:// or https:// URL template without spaces, control characters, or user info";

impl EditorSettings {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if let Some(destination) = self.ssh_destination.as_deref() {
            crate::daemon_client::ssh::validate_ssh_destination(destination)?;
        }
        if let Some(template) = self.editor_url_template.as_deref() {
            validate_url_template(template)?;
        }
        Ok(())
    }
}

impl super::ClientSettings {
    pub(super) fn sync_tokens(&self, path: &Path) -> Result<(), super::ClientSettingsError> {
        self.persist_tokens(path)
            .map_err(|source| super::ClientSettingsError::Write {
                path: path.to_owned(),
                source,
            })
    }
    fn persist_tokens(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.with_file_name("relay");
        if !dir.try_exists()? {
            if !self
                .daemons
                .iter()
                .any(|entry| matches!(entry.transport, super::RemoteTransport::Relay { .. }))
            {
                return Ok(());
            }
            fs::create_dir_all(&dir)?;
        }
        if !dir.symlink_metadata()?.is_dir() {
            return Err(std::io::Error::other("invalid Relay directory"));
        }
        let mut active = std::collections::HashSet::new();
        for entry in &self.daemons {
            if let super::RemoteTransport::Relay { target, .. } = &entry.transport {
                let name = target.token_name();
                let mut pending = target
                    .pending
                    .0
                    .lock()
                    .map_err(|_| std::io::Error::other("Relay token unavailable"))?;
                if let Some(token) = pending.as_ref() {
                    save(&dir.join(&name), token.as_bytes())?;
                    *pending = None;
                }
                active.insert(name);
            }
        }
        for item in fs::read_dir(dir)? {
            let item = item?;
            if let Some(name) = item.file_name().to_str()
                && !active.contains(name)
                && let Some(hash) = name.strip_prefix("token-")
                && URL_SAFE_NO_PAD
                    .decode(hash)
                    .is_ok_and(|hash| hash.len() == 32)
                && item.file_type()?.is_file()
            {
                fs::remove_file(item.path())?;
            }
        }
        Ok(())
    }

    pub(crate) fn relay_editor(&self, daemon: &str) -> Option<&EditorSettings> {
        self.daemons
            .iter()
            .find_map(|entry| match &entry.transport {
                super::RemoteTransport::Relay { target, editor } if target.id == daemon => {
                    Some(editor)
                }
                _ => None,
            })
    }

    pub(crate) fn set_relay_editor(&mut self, daemon: &str, editor: EditorSettings) -> bool {
        let Some(entry) = self
            .daemons
            .iter_mut()
            .find(|entry| entry.transport.id() == daemon)
        else {
            return false;
        };
        let super::RemoteTransport::Relay {
            editor: current, ..
        } = &mut entry.transport
        else {
            return false;
        };
        if *current == editor {
            return false;
        }
        *current = editor;
        true
    }
}

pub(crate) fn validate_url_template(template: &str) -> Result<(), &'static str> {
    if template.is_empty()
        || template
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || !(template.to_ascii_lowercase().starts_with("http://")
            || template.to_ascii_lowercase().starts_with("https://"))
        || !crate::model::agent_config::markdown_links::is_allowed_web_url(template)
    {
        return Err(INVALID_URL_TEMPLATE);
    }
    Ok(())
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
            pending: PendingToken(std::sync::Arc::new(std::sync::Mutex::new(Some(
                token.clone(),
            )))),
        },
        Invitation {
            secret: pair.one_time_secret,
            token: token.clone(),
        },
    ))
}

fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
    fn token_name(&self) -> String {
        let hash =
            URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{}:{}", self.id, self.relay_url)));
        format!("token-{hash}")
    }

    pub(crate) async fn open(self, invitation: Option<Invitation>) -> Result<zaino_relay::Client> {
        let id = DaemonId::from_public_key(decode(
            self.id.strip_prefix("relay:").context("Invalid Relay ID")?,
        )?);
        let token_name = self.token_name();
        let pairing = invitation.is_some();
        let pending = self.pending.clone();
        let (key, saved) = tokio::task::spawn_blocking(move || -> Result<_> {
            let dir = super::client_settings_path()?.with_file_name("relay");
            fs::create_dir_all(&dir)?;
            let key = private_key(&dir.join("client.key"))?;
            let path = dir.join(token_name);
            let saved = if pairing {
                String::new()
            } else {
                let value = pending
                    .0
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Relay token unavailable"))?;
                match value.as_ref() {
                    Some(token) => token.clone(),
                    None => fs::read_to_string(&path)?,
                }
            };
            Ok((key, saved))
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
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    use super::{EditorSettings, validate_url_template};

    #[test]
    fn relay_editor_settings_validate_and_round_trip() -> anyhow::Result<()> {
        let settings = EditorSettings {
            ssh_destination: Some("me@relay-host".into()),
            editor_url_template: Some("https://vscode.dev/tunnel/dev{path}".into()),
        };
        let json = serde_json::to_string(&settings)?;
        assert_eq!(serde_json::from_str::<EditorSettings>(&json)?, settings);
        assert_eq!(serde_json::to_string(&EditorSettings::default())?, "{}");
        assert!(settings.validate().is_ok());

        for destination in ["", "-oProxyCommand=id", "me@host;id", "me@host with space"] {
            let invalid = EditorSettings {
                ssh_destination: Some(destination.into()),
                editor_url_template: None,
            };
            assert!(
                invalid.validate().is_err(),
                "expected invalid SSH destination: {destination:?}"
            );
        }
        for template in [
            "http://localhost:8080{path}",
            "https://code.example.invalid/?folder={path}",
        ] {
            assert!(
                validate_url_template(template).is_ok(),
                "expected valid URL template: {template:?}"
            );
        }
        for template in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com/{path}",
            "https://user:pass@example.com/{path}",
            "https://example.com/a b",
            "https://example.com/\u{1b}[31m",
        ] {
            assert!(
                validate_url_template(template).is_err(),
                "expected invalid URL template: {template:?}"
            );
        }
        Ok(())
    }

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

#[test]
fn remove_token_after_save() -> anyhow::Result<()> {
    use super::{ClientSettings, RemoteDaemon, RemoteTransport};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let target = Target {
        id: "synthetic".into(),
        relay_url: "wss://example.invalid".into(),
        daemon_pubkey: [0; 32],
        pending: PendingToken::default(),
    };
    let token = dir.path().join("relay").join(target.token_name());
    fs::create_dir(dir.path().join("relay"))?;
    fs::write(&token, b"synthetic")?;
    let mut settings = ClientSettings::default();
    settings.daemons.push(RemoteDaemon {
        transport: RemoteTransport::Relay {
            target,
            editor: EditorSettings::default(),
        },
        label: String::new(),
    });
    settings.save_to_path(&path)?;
    settings.daemons.clear();
    assert!(settings.save_to_path(dir.path()).is_err());
    assert!(token.exists());
    settings.save_to_path(&path)?;
    assert!(!token.exists());
    Ok(())
}

#[test]
fn pairing_token_follows_saved_entry_and_cleanup_retries() -> anyhow::Result<()> {
    use super::{ClientSettings, RemoteDaemon, RemoteTransport};
    let root = tempfile::tempdir()?;
    let path = root.path().join("settings.json");
    let dir = root.path().join("relay");
    fs::create_dir(&dir)?;
    let field = URL_SAFE_NO_PAD.encode([1; 32]);
    let (target, _) = parse(&[
        "wss://example.invalid".into(),
        field.clone(),
        field.clone(),
        field,
        "synthetic".into(),
    ])?;
    let token = dir.join(target.token_name());
    let mut settings = ClientSettings::default();
    settings.save_to_path(&path)?;
    assert!(!token.exists());
    settings.daemons.push(RemoteDaemon {
        transport: RemoteTransport::Relay {
            target,
            editor: EditorSettings::default(),
        },
        label: String::new(),
    });
    settings.save_to_path(&path)?;
    assert_eq!(fs::read(&token)?, b"synthetic");
    assert!(!fs::read_to_string(&path)?.contains("synthetic"));
    settings.daemons.clear();
    settings.save_to_path(&path)?;
    fs::write(&token, b"stale")?;
    fs::write(dir.join("unrelated"), b"keep")?;
    settings.save_to_path(&path)?;
    assert!(!token.exists());
    assert!(dir.join("unrelated").exists());
    Ok(())
}
