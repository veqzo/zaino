//! Agent-attached image protocol types and wire constants.

use serde::{Deserialize, Serialize};

/// Method name for reading bytes of an image attached to a Session.
pub const METHOD_SESSION_IMAGE_READ: &str = "session.image.read";

/// Maximum image file size accepted by the Daemon (10 MiB).
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// Maximum raw image bytes returned per `session.image.read` response.
///
/// Base64 expands by 4/3, so 512 KiB encodes to ~683 KiB, staying well below
/// [`crate::MAX_FRAME_SIZE_BYTES`] (1 MiB) including JSON-RPC envelope overhead.
pub const MAX_IMAGE_CHUNK_BYTES: usize = 512 * 1024;

/// Maximum pixel width or height accepted for an agent-attached image.
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;

/// Supported image MIME types, determined by file content rather than extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageMediaType {
    /// PNG (`image/png`).
    Png,
    /// JPEG (`image/jpeg`).
    Jpeg,
    /// WebP (`image/webp`).
    Webp,
    /// GIF (`image/gif`).
    Gif,
}

impl ImageMediaType {
    /// Returns the HTTP/data MIME type.
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    /// Returns the lowercase file extension without a leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

/// Validates a Daemon-assigned `image_id` before using it in a filesystem path.
///
/// Accepts only ASCII lowercase/uppercase letters, digits, `-`, and `_`, with
/// length in `1..=64`.
#[must_use]
pub fn is_valid_image_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Parameters for `session.image.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionImageReadParams {
    /// Session that owns the attached image copy.
    pub session_id: String,
    /// Identifier from `SessionEventKind::AgentImageAttached`.
    pub image_id: String,
    /// Byte offset inside the stored image file.
    #[serde(default)]
    pub offset: u64,
    /// Requested number of raw bytes (capped by the Daemon at [`MAX_IMAGE_CHUNK_BYTES`]).
    #[serde(default = "default_chunk_length")]
    pub length: u32,
}

const fn default_chunk_length() -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "MAX_IMAGE_CHUNK_BYTES is 512 KiB, which always fits in u32"
    )]
    {
        MAX_IMAGE_CHUNK_BYTES as u32
    }
}

/// Result returned by `session.image.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionImageReadResult {
    /// Image identifier.
    pub image_id: String,
    /// Sanitized display name.
    pub name: String,
    /// Verified image type.
    pub media_type: ImageMediaType,
    /// Total byte length of the stored image file.
    pub byte_len: u64,
    /// Byte offset of this chunk.
    pub offset: u64,
    /// Standard base64-encoded bytes for `[offset..offset + decoded_len]`.
    pub data_base64: String,
    /// True when more bytes follow this chunk.
    pub has_more: bool,
}

/// Returns the plain-text fallback shown to older Clients that do not understand
/// `agent_image_attached` events.
#[must_use]
pub fn image_fallback_text(name: &str, caption: Option<&str>, width: u32, height: u32) -> String {
    match caption.filter(|text| !text.trim().is_empty()) {
        Some(caption) => format!("[Image: {caption} ({name}, {width}×{height})]"),
        None => format!("[Image: {name} ({width}×{height})]"),
    }
}

/// Fits an image of natural size `(width, height)` inside `(max_width, max_height)`
/// without upscaling, keeping its aspect ratio.
#[must_use]
pub fn fit_image_size(width: u32, height: u32, max_width: f32, max_height: f32) -> (f32, f32) {
    if width == 0 || height == 0 || max_width <= 0.0 || max_height <= 0.0 {
        return (max_width.max(1.0), 120.0);
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "image dimensions are bounded by MAX_IMAGE_DIMENSION (16384), exact in f32"
    )]
    let (w, h) = (width as f32, height as f32);
    let scale = (max_width / w).min(max_height / h).min(1.0);
    ((w * scale).max(1.0), (h * scale).max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_image_ids_strictly() {
        assert!(is_valid_image_id("img-0123456789abcdef"));
        assert!(is_valid_image_id("abc_123"));
        assert!(!is_valid_image_id(""));
        assert!(!is_valid_image_id("../secret"));
        assert!(!is_valid_image_id("img/1"));
        assert!(!is_valid_image_id("img\\1"));
        assert!(!is_valid_image_id("img.png"));
        assert!(!is_valid_image_id(&"a".repeat(65)));
    }

    #[test]
    fn fits_image_without_upscaling() {
        assert_eq!(fit_image_size(200, 100, 480.0, 360.0), (200.0, 100.0));
        assert_eq!(fit_image_size(960, 480, 480.0, 360.0), (480.0, 240.0));
        assert_eq!(fit_image_size(400, 720, 480.0, 360.0), (200.0, 360.0));
        assert_eq!(fit_image_size(1280, 800, 480.0, 360.0), (480.0, 300.0));
    }

    #[test]
    fn media_type_round_trips_and_chunk_fits_frame_limit() {
        for media in [
            ImageMediaType::Png,
            ImageMediaType::Jpeg,
            ImageMediaType::Webp,
            ImageMediaType::Gif,
        ] {
            let encoded = serde_json::to_string(&media).expect("serialize");
            let decoded: ImageMediaType = serde_json::from_str(&encoded).expect("deserialize");
            assert_eq!(decoded, media);
        }
        assert!(MAX_IMAGE_CHUNK_BYTES.div_ceil(3) * 4 < crate::MAX_FRAME_SIZE_BYTES);
    }
}
