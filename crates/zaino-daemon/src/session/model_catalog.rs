use std::collections::BTreeMap;
use std::path::Path;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use zaino_harness::FilePermissions;

use super::SessionManager;

pub(super) type Catalogs = BTreeMap<String, Vec<String>>;
const MAX_BYTES: usize = 256 * 1024;
const FILE: &str = "model-catalog.json";

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct CatalogFile {
    catalogs: Catalogs,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

fn read(path: &Path) -> std::io::Result<CatalogFile> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            let bytes = crate::import::read_bounded_bytes(path, MAX_BYTES as u64)?
                .ok_or(std::io::ErrorKind::InvalidData)?;
            Ok(serde_json::from_slice(&bytes)?)
        }
        Ok(_) => Err(std::io::ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(CatalogFile::default()),
        Err(error) => Err(error),
    }
}

pub(super) fn load(data: &Path) -> Catalogs {
    read(&data.join(FILE)).unwrap_or_default().catalogs
}

impl SessionManager {
    pub(crate) async fn model_catalogs(&self) -> Catalogs {
        self.model_catalogs.lock().await.clone()
    }

    pub(super) async fn cache_models(&self, harness: &str, models: Vec<String>) -> bool {
        let mut catalogs = self.model_catalogs.lock().await;
        if catalogs.get(harness) == Some(&models) {
            return false;
        }
        catalogs.insert(harness.to_owned(), models);
        self.notifications.lists_changed();
        true
    }

    pub(super) async fn save_catalogs_if_changed(&self, changed: bool) {
        if !changed {
            return;
        }
        // Snapshot after acquiring the writer so delayed saves cannot restore stale models.
        let writer = self.catalog_writer.clone().lock_owned().await;
        let catalogs = self.model_catalogs().await;
        let path = self.paths.data_dir().join(FILE);
        // Keep the lock in the writer so cancellation cannot reorder disk updates.
        let saved = tokio::task::spawn_blocking(move || {
            let _writer = writer;
            let mut file = read(&path)?;
            file.catalogs = catalogs;
            let bytes = serde_json::to_vec(&file)?;
            if bytes.len() > MAX_BYTES {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            write_bytes_atomic_nofollow(&path, &bytes, FilePermissions::UserOnly)
        })
        .await;
        if !matches!(saved, Ok(Ok(()))) {
            tracing::warn!("Could not save model catalog");
        }
    }
}
