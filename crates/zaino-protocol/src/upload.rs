//! Connection-local file transfer. Send chunks sequentially.
use serde::{Deserialize, Serialize};

/// A completed upload in the target Session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAttachment {
    /// Original file name supplied to session.upload.
    pub name: String,
    /// Exact path returned in the upload receipt.
    pub path: String,
}

/// Display text stored in prompt events, independent of temporary upload paths.
#[must_use]
pub fn timeline_text(text: &str, attachments: &[PromptAttachment]) -> String {
    match attachments.first() {
        Some(file) => format!("{text}\n\nAttached file: {}", file.name),
        None => text.to_owned(),
    }
}

/// Image type declared by an attachment's file extension.
#[must_use]
pub fn image_type(name: &str) -> Option<crate::ImageMediaType> {
    use crate::ImageMediaType;
    match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => Some(ImageMediaType::Png),
        "jpg" | "jpeg" => Some(ImageMediaType::Jpeg),
        "webp" => Some(ImageMediaType::Webp),
        "gif" => Some(ImageMediaType::Gif),
        _ => None,
    }
}

/// Append a chunk to the current upload.
pub const METHOD_SESSION_UPLOAD: &str = "session.upload";

/// Metadata must match across chunks. Offset zero starts a new transfer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chunk {
    /// Destination Session.
    pub session_id: String,
    /// Display name only.
    pub name: String,
    /// Declared media type.
    pub mime: String,
    /// Decoded byte position.
    pub offset: usize,
    /// Expected decoded file length.
    pub total: usize,
    /// Standard base64.
    pub data: String,
}

/// Acknowledgement of one chunk.
#[derive(Debug, Serialize, Deserialize)]
pub struct Receipt {
    /// Absolute Daemon path after the final chunk.
    pub path: Option<String>,
}
