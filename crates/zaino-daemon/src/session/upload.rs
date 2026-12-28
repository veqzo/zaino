use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::io::Write as _;
use tokio::sync::Mutex;
use zaino_protocol::{
    JsonRpcError,
    upload::{Chunk, PromptAttachment, Receipt},
};

pub(super) struct Attachments {
    pub(super) root: tempfile::TempDir,
    files: std::collections::HashMap<String, UploadedFile>,
}

#[derive(Clone)]
struct UploadedFile {
    name: String,
    mime: &'static str,
    digest: [u8; 32],
}

pub(super) struct VerifiedAttachment {
    pub(super) text: String,
    pub(super) image: Option<Value>,
}

impl super::SessionEntry {
    pub(super) async fn verify_attachment(
        &self,
        attachments: &[PromptAttachment],
        include_image: bool,
    ) -> Result<Option<VerifiedAttachment>, super::SessionError> {
        use super::SessionError::InvalidAttachment;
        let attachment = match attachments {
            [] => return Ok(None),
            [file] => file,
            _ => return Err(InvalidAttachment),
        };
        let file = self
            .attachments
            .lock()
            .await
            .as_ref()
            .and_then(|dir| dir.files.get(&attachment.path))
            .filter(|file| file.name == attachment.name)
            .cloned()
            .ok_or(InvalidAttachment)?;
        let path = attachment.path.clone();
        let image = file.mime.starts_with("image/");
        let unavailable = if image {
            super::SessionError::ImageUnavailable
        } else {
            InvalidAttachment
        };
        let verified = tokio::task::spawn_blocking(move || {
            let file_path = std::path::Path::new(&path);
            for item in [file_path.parent()?, file_path] {
                let meta = item.symlink_metadata().ok()?;
                if crate::import::is_store_link(&meta) {
                    return None;
                }
            }
            let bytes = super::images::read_bounded_regular_file(file_path).ok()?;
            if <[u8;32]>::from(Sha256::digest(&bytes)) != file.digest {
                return None;
            }
            let image = (image && include_image).then(|| {
                serde_json::json!({"type":"image","mimeType":file.mime,"data":STANDARD.encode(bytes)})
            });
            Some(VerifiedAttachment {text:format!("\n\nAttachment ({}): {path}",file.name),image})
        }).await.ok().flatten();
        verified.map(Some).ok_or(unavailable)
    }
}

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
        uploads: &Mutex<Vec<Transfer>>,
        params: Option<Value>,
    ) -> Result<Value, JsonRpcError> {
        let mut uploads = uploads.lock().await;
        let params = params.unwrap_or_default();
        if params == serde_json::json!({"cancel":true}) {
            // Legacy Clients only know about the most recent unfinished upload.
            uploads.pop();
            return Ok(serde_json::json!({"path":null}));
        }
        if params["cancel"] == true {
            let id = params["session_id"].as_str().ok_or_else(invalid)?;
            uploads.retain(|transfer| transfer.session_id != id);
            return Ok(serde_json::json!({"path":null}));
        }
        let chunk: Chunk = serde_json::from_value(params).map_err(|_| invalid())?;
        let prior = uploads
            .iter()
            .position(|t| t.session_id == chunk.session_id)
            .map(|index| uploads.remove(index));
        let image = zaino_protocol::upload::image_type(&chunk.name);
        let mime = match chunk.name.rsplit_once('.') {
            Some((_, "md")) => "text/markdown",
            Some((_, "txt")) => "text/plain",
            _ => image.ok_or_else(invalid)?.mime_type(),
        };
        if chunk.mime != mime || !(1..=10 * 1024 * 1024).contains(&chunk.total) {
            return Err(if image.is_some() {
                JsonRpcError::invalid_params("Check the image type and size (up to 10 MiB)")
            } else {
                invalid()
            });
        }
        if chunk.name.len() > 255
            || chunk.name.starts_with('.')
            || chunk.name.contains(['/', '\\', ':'])
            || chunk.name.chars().any(char::is_control)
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
            drop(prior);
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
            if let Some(expected) = image {
                transfer = tokio::task::spawn_blocking(move || {
                    validate_image(&transfer.bytes, expected)?;
                    Ok::<_, JsonRpcError>(transfer)
                })
                .await
                .map_err(|_| invalid())??;
            } else if std::str::from_utf8(&transfer.bytes)
                .map_err(|_| invalid())?
                .chars()
                .any(|c| c.is_control() && !c.is_ascii_whitespace())
            {
                return Err(invalid());
            }
            let mut dir = entry.attachments.lock().await;
            if dir.is_none() {
                let builder = tempfile::Builder::new();
                #[cfg(unix)]
                let builder = {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mut builder = builder;
                    builder.permissions(std::fs::Permissions::from_mode(0o700));
                    builder
                };
                *dir = Some(Attachments {
                    root: builder.tempdir().map_err(io_error)?,
                    files: std::collections::HashMap::new(),
                });
            }
            let attachments = dir.as_mut().ok_or_else(invalid)?;
            let root = attachments.root.path().to_owned();
            let (file, digest) = tokio::task::spawn_blocking(move || {
                let metadata = root.symlink_metadata()?;
                if !metadata.is_dir() || crate::import::is_store_link(&metadata) {
                    return Err(std::io::Error::other("Invalid attachment directory"));
                }
                let mut file = tempfile::NamedTempFile::new_in(root)?;
                file.write_all(&transfer.bytes)?;
                Ok::<_, std::io::Error>((file, Sha256::digest(&transfer.bytes).into()))
            })
            .await
            .map_err(|_| invalid())?
            .map_err(io_error)?;
            let path = file.path().to_str().ok_or_else(invalid)?.to_owned();
            file.keep().map_err(|e| io_error(e.error))?;
            attachments.files.insert(
                path.clone(),
                UploadedFile {
                    name: chunk.name,
                    mime,
                    digest,
                },
            );
            Some(path)
        } else {
            uploads.push(transfer);
            None
        };
        serde_json::to_value(Receipt { path }).map_err(|_| invalid())
    }
}

fn validate_image(
    bytes: &[u8],
    expected: zaino_protocol::ImageMediaType,
) -> Result<(), JsonRpcError> {
    let refused = || {
        JsonRpcError::invalid_params(
            "Invalid image. Check the file type and dimensions (up to 40 megapixels).",
        )
    };
    let (actual, _, _) = super::images::detect_and_measure(bytes).map_err(|_| refused())?;
    if actual != expected {
        return Err(refused());
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| refused())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits.max_image_width = Some(zaino_protocol::MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(zaino_protocol::MAX_IMAGE_DIMENSION);
    reader.limits(limits);
    reader.decode().map_err(|_| refused())?;
    Ok(())
}

fn invalid() -> JsonRpcError {
    JsonRpcError::invalid_params("Invalid attachment chunk")
}
fn io_error(_: std::io::Error) -> JsonRpcError {
    JsonRpcError::domain_error("Cannot store attachment")
}
