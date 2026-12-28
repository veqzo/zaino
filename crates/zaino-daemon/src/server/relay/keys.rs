use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use zaino_protocol::noise;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    private: [u8; 32],
    public: [u8; 32],
    registration: [u8; 32],
}

pub(super) struct Keys {
    identity: Identity,
    file: PathBuf,
    clients: Vec<[u8; 32]>,
    pending: Option<(Instant, [u8; 32])>,
}

pub(super) fn save(file: &Path, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(
        file.parent()
            .ok_or_else(|| anyhow::anyhow!("missing directory"))?,
    )?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(file)?;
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
        let clients = serde_json::from_slice(&std::fs::read(&file)?)?;
        Ok(Self {
            identity,
            file,
            clients,
            pending: None,
        })
    }
    pub(super) fn issue(&mut self) -> Result<[u8; 32]> {
        let secret = random()?;
        self.pending = Some((Instant::now(), secret));
        Ok(secret)
    }
    pub(super) fn authorize(&mut self, key: &[u8; 32], secret: Option<&[u8]>) -> Result<bool> {
        let Some(secret) = secret else {
            return Ok(self.clients.contains(key));
        };
        let Some((issued, expected)) = self.pending else {
            return Ok(false);
        };
        if issued.elapsed() >= Duration::from_secs(300)
            || !bool::from(expected.as_slice().ct_eq(secret))
        {
            return Ok(false);
        }
        if !self.clients.contains(key) {
            let mut clients = self.clients.clone();
            clients.push(*key);
            save(&self.file, &serde_json::to_vec(&clients)?)?;
            self.clients = clients;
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
