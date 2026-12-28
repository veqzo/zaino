use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::io::Write as _;
use tokio::sync::Mutex;
use zaino_protocol::{
    JsonRpcError,
    upload::{Chunk, Receipt},
};

static ACTIVE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub(crate) struct Transfer {
    _permit: tokio::sync::SemaphorePermit<'static>,
    name: String,
    total: usize,
    session_id: String,
    bytes: Vec<u8>,
}

impl super::SessionManager {
    pub(crate) async fn upload(
        &self,
        slot: &Mutex<Option<Transfer>>,
        params: Option<Value>,
    ) -> Result<Value, JsonRpcError> {
        let mut slot = slot.lock().await;
        let prior = slot.take();
        if params == Some(serde_json::json!({"cancel":true})) {
            return Ok(serde_json::json!({"path":null}));
        }
        let chunk: Chunk =
            serde_json::from_value(params.unwrap_or_default()).map_err(|_| invalid())?;
        let mime = match chunk.name.rsplit_once('.') {
            Some((_, "md")) => "text/markdown",
            Some((_, "txt")) => "text/plain",
            _ => return Err(invalid()),
        };
        if chunk.mime != mime
            || chunk.name.len() > 255
            || chunk.name.starts_with('.')
            || chunk.name.contains(['/', '\\', ':'])
            || chunk.name.chars().any(char::is_control)
            || !(1..=10 * 1024 * 1024).contains(&chunk.total)
            || chunk.data.is_empty()
        {
            return Err(invalid());
        }
        let entry = self
            .lookup(&chunk.session_id)
            .await
            .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
        let _guard = entry.lifecycle.lock().await;
        if entry.record.lock().await.dto.archived {
            return Err(invalid());
        }
        let mut transfer = if chunk.offset == 0 {
            Transfer {
                _permit: ACTIVE
                    .try_acquire()
                    .map_err(|_| JsonRpcError::domain_error("Too many uploads"))?,
                name: chunk.name.clone(),
                total: chunk.total,
                session_id: chunk.session_id.clone(),
                bytes: Vec::new(),
            }
        } else {
            prior.ok_or_else(invalid)?
        };
        if transfer.total != chunk.total
            || transfer.name != chunk.name
            || transfer.bytes.len() != chunk.offset
            || transfer.session_id != chunk.session_id
        {
            return Err(invalid());
        }
        STANDARD
            .decode_vec(&chunk.data, &mut transfer.bytes)
            .map_err(|_| invalid())?;
        if transfer.bytes.len() > chunk.total {
            return Err(invalid());
        }
        let path = if transfer.bytes.len() == chunk.total {
            if std::str::from_utf8(&transfer.bytes)
                .map_err(|_| invalid())?
                .chars()
                .any(|c| c.is_control() && !c.is_ascii_whitespace())
            {
                return Err(invalid());
            }
            let mut dir = entry.attachments.lock().await;
            if dir.is_none() {
                let mut builder = tempfile::Builder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    builder.permissions(std::fs::Permissions::from_mode(0o700));
                }
                *dir = Some(builder.tempdir().map_err(io_error)?);
            }
            let root = dir.as_ref().ok_or_else(invalid)?.path().to_owned();
            let file = tokio::task::spawn_blocking(move || {
                let metadata = root.symlink_metadata()?;
                if !metadata.is_dir() || crate::import::is_store_link(&metadata) {
                    return Err(std::io::Error::other("Invalid attachment directory"));
                }
                let mut file = tempfile::NamedTempFile::new_in(root)?;
                file.write_all(&transfer.bytes)?;
                Ok::<_, std::io::Error>(file)
            })
            .await
            .map_err(|_| invalid())?
            .map_err(io_error)?;
            let path = file.path().to_str().ok_or_else(invalid)?.to_owned();
            file.keep().map_err(|e| io_error(e.error))?;
            Some(path)
        } else {
            *slot = Some(transfer);
            None
        };
        serde_json::to_value(Receipt { path }).map_err(|_| invalid())
    }
}

fn invalid() -> JsonRpcError {
    JsonRpcError::invalid_params("Invalid attachment chunk")
}
fn io_error(_: std::io::Error) -> JsonRpcError {
    JsonRpcError::domain_error("Cannot store attachment")
}
