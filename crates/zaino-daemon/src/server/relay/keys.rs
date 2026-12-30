use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use zaino_protocol::noise;
use zaino_protocol::{ClientName, relay::PairedClient};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    private: [u8; 32],
    public: [u8; 32],
    registration: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
enum Entry {
    Legacy([u8; 32]),
    Named { key: [u8; 32], name: ClientName },
}
impl Entry {
    fn key(&self) -> &[u8; 32] {
        match self {
            Self::Legacy(key) | Self::Named { key, .. } => key,
        }
    }
    fn id(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.key())
    }
}

fn read(file: &Path) -> Result<Vec<Entry>> {
    let entries: Vec<Entry> =
        serde_json::from_slice(&std::fs::read(file).context("cannot read paired_clients.json")?)
            .context("damaged paired_clients.json")?;
    let mut keys = std::collections::HashSet::new();
    ensure!(
        entries.iter().all(|e| keys.insert(e.key())),
        "duplicate key in paired_clients.json"
    );
    Ok(entries)
}

pub(crate) fn list(dir: &Path) -> Result<Vec<PairedClient>> {
    Ok(read(&dir.join("paired_clients.json"))?
        .into_iter()
        .map(|entry| PairedClient {
            id: entry.id(),
            name: match entry {
                Entry::Legacy(_) => ClientName::new("Unnamed Client"),
                Entry::Named { name, .. } => name,
            },
        })
        .collect())
}

pub(super) struct Keys {
    pub(super) routes: super::ClientRoutes,
    active: super::HashMap<[u8; 32], super::CancellationToken>,
    identity: Identity,
    file: PathBuf,
    clients: Vec<Entry>,
    pending: Option<(Instant, [u8; 32])>,
}

pub(super) fn save(file: &Path, bytes: &[u8]) -> Result<()> {
    crate::generate::atomic_write::write_bytes_atomic_nofollow(
        file,
        bytes,
        zaino_config::FilePermissions::UserOnly,
    )?;
    Ok(())
}

fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes)
}
impl Keys {
    pub(super) fn public(&self) -> [u8; 32] {
        self.identity.public
    }
    pub(super) fn private(&self) -> [u8; 32] {
        self.identity.private
    }
    pub(super) fn registration(&self) -> [u8; 32] {
        self.identity.registration
    }
    pub(super) fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("relay_identity.json");
        let file = dir.join("paired_clients.json");
        let absent = missing(&path)?;
        let no_clients = missing(&file)?;
        if absent && no_clients {
            let pair = noise::generate_keypair()?;
            let identity = Identity {
                private: pair.private.as_slice().try_into()?,
                public: pair.public.as_slice().try_into()?,
                registration: random()?,
            };
            save(&path, &serde_json::to_vec(&identity)?)?;
            save(&file, b"[]")?;
        }
        let identity: Identity = serde_json::from_slice(&std::fs::read(path)?)?;
        let (_, hello) = noise::Client::start(&identity.private, &identity.public)?;
        noise::Daemon::new(&identity.private)?.hello(&hello)?;
        let clients = read(&file)?;
        Ok(Self {
            routes: super::ClientRoutes::default(),
            active: super::HashMap::new(),
            identity,
            file,
            clients,
            pending: None,
        })
    }
    pub(super) fn connection(
        &mut self,
        key: [u8; 32],
        shutdown: &super::CancellationToken,
    ) -> super::CancellationToken {
        self.active
            .entry(key)
            .or_insert_with(|| shutdown.child_token())
            .child_token()
    }
    pub(super) fn revoke(&mut self, id: &str) -> Result<Vec<super::ClientId>> {
        let mut clients = self.clients.clone();
        let index = clients
            .iter()
            .position(|entry| entry.id() == id)
            .context("unknown paired Client")?;
        let removed = clients.remove(index);
        self.pending = None;
        // Keep a cancelled token until persistence succeeds so a failed revoke can be retried.
        self.active.entry(*removed.key()).or_default().cancel();
        let mut ids = Vec::new();
        for (&id, route) in super::client_routes(&self.routes)?.iter() {
            if route.key.as_ref() == Some(removed.key()) {
                route.stop.cancel();
                ids.push(id);
            }
        }
        self.replace(clients)?;
        self.active.remove(removed.key());
        Ok(ids)
    }
    fn replace(&mut self, clients: Vec<Entry>) -> Result<()> {
        ensure!(
            read(&self.file)? == self.clients,
            "paired_clients.json changed"
        );
        save(&self.file, &serde_json::to_vec(&clients)?)?;
        self.clients = clients;
        Ok(())
    }
    pub(super) fn rename(&mut self, key: [u8; 32], name: ClientName) -> Result<()> {
        let mut clients = self.clients.clone();
        let entry = clients
            .iter_mut()
            .find(|e| e.key() == &key)
            .context("Client revoked")?;
        *entry = Entry::Named { key, name };
        if clients != self.clients {
            self.replace(clients)?;
        }
        Ok(())
    }
    pub(super) fn issue(&mut self) -> Result<[u8; 32]> {
        ensure!(
            read(&self.file)? == self.clients,
            "paired_clients.json changed"
        );
        let secret = random()?;
        self.pending = Some((Instant::now(), secret));
        Ok(secret)
    }
    pub(super) fn authorize(&mut self, key: &[u8; 32], secret: Option<&[u8]>) -> Result<bool> {
        if self
            .active
            .get(key)
            .is_some_and(super::CancellationToken::is_cancelled)
        {
            return Ok(false);
        }
        let Some(secret) = secret else {
            return Ok(self.clients.iter().any(|e| e.key() == key));
        };
        let Some((issued, expected)) = self.pending else {
            return Ok(false);
        };
        if issued.elapsed() >= Duration::from_secs(300)
            || !bool::from(expected.as_slice().ct_eq(secret))
        {
            return Ok(false);
        }
        if !self.clients.iter().any(|e| e.key() == key) {
            let mut clients = self.clients.clone();
            clients.push(Entry::Legacy(*key));
            self.replace(clients)?;
        }
        self.pending = None;
        Ok(true)
    }
}
fn missing(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "invalid relay file");
            Ok(false)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}
