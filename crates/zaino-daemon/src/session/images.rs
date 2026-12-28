//! Untrusted agent image inspection, storage, and chunked reading.

use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use zaino_protocol::{
    ImageMediaType, MAX_IMAGE_BYTES, MAX_IMAGE_CHUNK_BYTES, MAX_IMAGE_DIMENSION,
    SessionImageReadResult, is_valid_image_id,
};

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::paths::create_private_dir_all;
use zaino_harness::FilePermissions;

/// Error returned when inspecting, storing, or reading an agent-attached image.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ImageError {
    /// Empty or malformed path.
    #[error("Image path is empty or invalid.")]
    InvalidPath,
    /// File does not exist.
    #[error("Image file not found.")]
    NotFound,
    /// Path points to a directory rather than an image file.
    #[error("Path is a folder, not an image file.")]
    IsDirectory,
    /// Path is not a regular file (e.g., FIFO, socket, or device).
    #[error("Path is not a regular image file.")]
    NotRegularFile,
    /// File exceeds [`MAX_IMAGE_BYTES`].
    #[error("Image exceeds the 10 MB limit.")]
    TooLarge,
    /// Content magic bytes do not match PNG, JPEG, WebP, or GIF.
    #[error("Unsupported image type. Use PNG, JPEG, WebP, or GIF.")]
    UnsupportedType,
    /// Header is corrupt or dimensions are outside valid bounds.
    #[error("Image header is invalid or dimensions exceed supported limits.")]
    InvalidHeader,
    /// Invalid image ID (path traversal guard).
    #[error("Invalid image ID.")]
    InvalidId,
    /// Underlying filesystem error.
    #[error("Failed to read or store image: {0}")]
    Io(#[from] std::io::Error),
}

/// Verified image bytes and parsed metadata ready to persist for a Session.
pub(crate) struct InspectedImage {
    pub(crate) image_id: String,
    pub(crate) name: String,
    pub(crate) caption: Option<String>,
    pub(crate) media_type: ImageMediaType,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bytes: Vec<u8>,
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Generates a random, path-safe image identifier (`img-<24 hex chars>`).
pub(crate) fn new_image_id() -> Result<String, ImageError> {
    let mut raw = [0u8; 12];
    getrandom::fill(&mut raw)
        .map_err(|_| std::io::Error::other("cannot generate random image ID"))?;
    let mut id = String::with_capacity(4 + raw.len() * 2);
    id.push_str("img-");
    for byte in raw {
        id.push(char::from(HEX[usize::from(byte >> 4)]));
        id.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(id)
}

/// Reads an untrusted image path with size bounds and validates its content header.
pub(crate) fn inspect_image_file(
    raw_path: &str,
    raw_name: Option<&str>,
    raw_caption: Option<&str>,
) -> Result<InspectedImage, ImageError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ImageError::InvalidPath);
    }
    let path = Path::new(trimmed);
    let bytes = read_bounded_regular_file(path)?;
    let (media_type, width, height) = detect_and_measure(&bytes)?;
    let name = sanitize_display_name(raw_name, path, media_type);
    let caption = sanitize_caption(raw_caption);
    let image_id = new_image_id()?;
    Ok(InspectedImage {
        image_id,
        name,
        caption,
        media_type,
        width,
        height,
        bytes,
    })
}

fn refuses_image_path(path: &Path, windows: bool) -> bool {
    if !windows {
        return false;
    }
    match path.as_os_str().as_encoded_bytes() {
        [b'\\', b'\\', b'?', b'\\', drive, b':', b'\\', ..] if drive.is_ascii_alphabetic() => false,
        [b'/' | b'\\', b'/' | b'\\', ..] => true,
        _ => false,
    }
}

pub(super) fn read_bounded_regular_file(path: &Path) -> Result<Vec<u8>, ImageError> {
    if refuses_image_path(path, cfg!(windows)) {
        return Err(ImageError::InvalidPath);
    }
    let meta = fs::metadata(path).map_err(|err| match err.kind() {
        ErrorKind::NotFound => ImageError::NotFound,
        _ => ImageError::Io(err),
    })?;
    if meta.is_dir() {
        return Err(ImageError::IsDirectory);
    }
    if !meta.is_file() {
        return Err(ImageError::NotRegularFile);
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    let file = File::open(path).map_err(|err| match err.kind() {
        ErrorKind::NotFound => ImageError::NotFound,
        _ => ImageError::Io(err),
    })?;
    let opened_meta = file.metadata()?;
    if opened_meta.is_dir() {
        return Err(ImageError::IsDirectory);
    }
    if !opened_meta.is_file() {
        return Err(ImageError::NotRegularFile);
    }
    if opened_meta.len() > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(opened_meta.len()).unwrap_or(0));
    file.take(MAX_IMAGE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    Ok(bytes)
}

/// Detects PNG, JPEG, WebP, or GIF from magic bytes and extracts `(width, height)`.
pub(crate) fn detect_and_measure(bytes: &[u8]) -> Result<(ImageMediaType, u32, u32), ImageError> {
    let (media, width, height) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (w, h) = parse_png_dimensions(bytes)?;
        (ImageMediaType::Png, w, h)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let (w, h) = parse_gif_dimensions(bytes)?;
        (ImageMediaType::Gif, w, h)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let (w, h) = parse_webp_dimensions(bytes)?;
        (ImageMediaType::Webp, w, h)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let (w, h) = parse_jpeg_dimensions(bytes)?;
        (ImageMediaType::Jpeg, w, h)
    } else {
        return Err(ImageError::UnsupportedType);
    };
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || u64::from(width) * u64::from(height) > 40_000_000
    {
        return Err(ImageError::InvalidHeader);
    }
    Ok((media, width, height))
}

fn parse_png_dimensions(bytes: &[u8]) -> Result<(u32, u32), ImageError> {
    if bytes.len() < 24 {
        return Err(ImageError::InvalidHeader);
    }
    let chunk_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if chunk_len < 13 || &bytes[12..16] != b"IHDR" {
        return Err(ImageError::InvalidHeader);
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Ok((width, height))
}

fn parse_gif_dimensions(bytes: &[u8]) -> Result<(u32, u32), ImageError> {
    if bytes.len() < 10 {
        return Err(ImageError::InvalidHeader);
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    Ok((width, height))
}

fn parse_webp_dimensions(bytes: &[u8]) -> Result<(u32, u32), ImageError> {
    if bytes.len() < 21 {
        return Err(ImageError::InvalidHeader);
    }
    let chunk = &bytes[12..16];
    let payload = &bytes[20..];
    match chunk {
        b"VP8X" => {
            if payload.len() < 10 {
                return Err(ImageError::InvalidHeader);
            }
            let w_minus_1 = u32::from_le_bytes([payload[4], payload[5], payload[6], 0]);
            let h_minus_1 = u32::from_le_bytes([payload[7], payload[8], payload[9], 0]);
            Ok((w_minus_1.saturating_add(1), h_minus_1.saturating_add(1)))
        }
        b"VP8L" => {
            if payload.len() < 5 || payload[0] != 0x2F {
                return Err(ImageError::InvalidHeader);
            }
            let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let width = (bits & 0x3FFF).saturating_add(1);
            let height = ((bits >> 14) & 0x3FFF).saturating_add(1);
            Ok((width, height))
        }
        b"VP8 " => {
            if payload.len() < 10 || payload[3..6] != [0x9D, 0x01, 0x2A] {
                return Err(ImageError::InvalidHeader);
            }
            let width = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
            Ok((width, height))
        }
        _ => Err(ImageError::InvalidHeader),
    }
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Result<(u32, u32), ImageError> {
    let mut pos = 2usize;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if pos + 2 > bytes.len() {
            return Err(ImageError::InvalidHeader);
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err(ImageError::InvalidHeader);
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if seg_len < 7 {
                return Err(ImageError::InvalidHeader);
            }
            let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            return Ok((width, height));
        }
        pos += seg_len;
    }
    Err(ImageError::InvalidHeader)
}

fn strip_unsafe_chars(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| !ch.is_control() && !zaino_protocol::is_bidi_or_zero_width_format(ch))
        .collect()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn sanitize_display_name(
    raw_name: Option<&str>,
    fallback_path: &Path,
    media_type: ImageMediaType,
) -> String {
    let candidate = raw_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| fallback_path.file_name().and_then(|name| name.to_str()))
        .unwrap_or("image");
    let stripped = strip_unsafe_chars(candidate)
        .replace(':', "")
        .replace(['/', '\\'], "_")
        .trim()
        .trim_start_matches('.')
        .to_owned();
    let extension = media_type.extension();
    let stem = stripped
        .rsplit_once('.')
        .map_or(stripped.as_str(), |(stem, _)| stem);
    let bounded = truncate_chars(stem, 119 - extension.len());
    let stem = if bounded.trim().is_empty() {
        "image"
    } else {
        bounded.trim()
    };
    format!("{stem}.{extension}")
}

fn sanitize_caption(raw_caption: Option<&str>) -> Option<String> {
    let raw = raw_caption?;
    let cleaned = strip_unsafe_chars(raw).trim().to_owned();
    if cleaned.is_empty() {
        None
    } else {
        Some(truncate_chars(&cleaned, 280))
    }
}

/// Persists verified image bytes inside `<session_dir>/images/<image_id>.<ext>`.
pub(crate) fn store_session_image(
    session_dir: &Path,
    image: &InspectedImage,
) -> Result<PathBuf, ImageError> {
    if !is_valid_image_id(&image.image_id) {
        return Err(ImageError::InvalidId);
    }
    let dir = session_dir.join("images");
    create_private_dir_all(&dir)?;
    let path = dir.join(format!(
        "{}.{}",
        image.image_id,
        image.media_type.extension()
    ));
    write_bytes_atomic_nofollow(&path, &image.bytes, FilePermissions::UserOnly)?;
    Ok(path)
}

/// Reads a bounded chunk from `<session_dir>/images/<image_id>.<ext>`.
pub(crate) fn read_session_image_chunk(
    session_dir: &Path,
    image_id: &str,
    offset: u64,
    length: u32,
) -> Result<SessionImageReadResult, ImageError> {
    if !is_valid_image_id(image_id) {
        return Err(ImageError::InvalidId);
    }
    let dir = session_dir.join("images");
    let mut found = None;
    for media in [
        ImageMediaType::Png,
        ImageMediaType::Jpeg,
        ImageMediaType::Webp,
        ImageMediaType::Gif,
    ] {
        let candidate = dir.join(format!("{image_id}.{}", media.extension()));
        if let Ok(meta) = fs::symlink_metadata(&candidate)
            && meta.is_file()
        {
            found = Some((media, candidate));
            break;
        }
    }
    let Some((media_type, path)) = found else {
        return Err(ImageError::NotFound);
    };
    let mut file = File::open(&path)?;
    let total_len = file.metadata()?.len();
    if offset > total_len {
        return Err(ImageError::InvalidPath);
    }
    let chunk_len = usize::try_from(length)
        .unwrap_or(MAX_IMAGE_CHUNK_BYTES)
        .min(MAX_IMAGE_CHUNK_BYTES);
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; chunk_len];
    let mut read = 0usize;
    while read < chunk_len {
        let n = file.read(&mut buf[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    buf.truncate(read);
    let has_more = offset.saturating_add(read as u64) < total_len;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&buf);
    Ok(SessionImageReadResult {
        image_id: image_id.to_owned(),
        name: format!("{image_id}.{}", media_type.extension()),
        media_type,
        byte_len: total_len,
        offset,
        data_base64,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_excessive_pixel_count() {
        assert!(detect_and_measure(&tiny_png(8000, 5000)).is_ok());
        assert!(detect_and_measure(&tiny_png(8000, 5001)).is_err());
    }

    #[test]
    fn refuses_network_and_device_paths() {
        for path in [
            r"\\host\share",
            "//host/share",
            r"\\?\UNC\host\share",
            r"\\.\pipe\x",
            r"\\wsl$\linux\x",
            r"/\host\share",
        ] {
            assert!(refuses_image_path(Path::new(path), true));
        }
        assert!(!refuses_image_path(Path::new(r"\\?\C:\tmp\x"), true));
        assert!(!refuses_image_path(Path::new("//tmp/x"), false));
    }

    #[cfg(unix)]
    #[test]
    fn reads_double_slash_local_image() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("x.png");
        std::fs::write(&path, tiny_png(1, 1)).expect("write");
        assert!(inspect_image_file(&format!("/{}", path.display()), None, None).is_ok());
    }

    fn tiny_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes
    }

    fn tiny_gif(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = Vec::from(*b"GIF89a");
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes
    }

    fn tiny_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        bytes.extend_from_slice(&[0u8; 14]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
        bytes
    }

    fn tiny_webp_vp8l(width: u32, height: u32) -> Vec<u8> {
        let bits = (width - 1) | ((height - 1) << 14);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&17u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8L");
        bytes.extend_from_slice(&5u32.to_le_bytes());
        bytes.push(0x2F);
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes
    }

    #[test]
    fn detects_all_four_supported_formats_by_content() {
        assert_eq!(
            detect_and_measure(&tiny_png(1280, 800)).expect("png"),
            (ImageMediaType::Png, 1280, 800)
        );
        assert_eq!(
            detect_and_measure(&tiny_gif(320, 240)).expect("gif"),
            (ImageMediaType::Gif, 320, 240)
        );
        assert_eq!(
            detect_and_measure(&tiny_jpeg(640, 480)).expect("jpeg"),
            (ImageMediaType::Jpeg, 640, 480)
        );
        assert_eq!(
            detect_and_measure(&tiny_webp_vp8l(800, 600)).expect("webp"),
            (ImageMediaType::Webp, 800, 600)
        );
    }

    #[test]
    fn rejects_unsupported_content_even_with_png_extension() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fake.png");
        fs::write(&path, b"not actually a png").expect("write");
        let err = inspect_image_file(&path.to_string_lossy(), None, None)
            .err()
            .expect("must fail");
        assert!(matches!(err, ImageError::UnsupportedType));
    }

    #[test]
    fn rejects_missing_folder_and_oversized_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.png");
        assert!(matches!(
            inspect_image_file(&missing.to_string_lossy(), None, None),
            Err(ImageError::NotFound)
        ));
        assert!(matches!(
            inspect_image_file(&dir.path().to_string_lossy(), None, None),
            Err(ImageError::IsDirectory)
        ));
        let large = dir.path().join("huge.png");
        let mut data = tiny_png(10, 10);
        data.resize(usize::try_from(MAX_IMAGE_BYTES).expect("fits") + 1, 0);
        fs::write(&large, data).expect("write");
        assert!(matches!(
            inspect_image_file(&large.to_string_lossy(), None, None),
            Err(ImageError::TooLarge)
        ));
    }

    #[test]
    fn image_name_uses_detected_extension() {
        let dir = tempfile::tempdir().expect("valid GIF fixture");
        let path = dir.path().join("report.hta");
        fs::write(&path, tiny_gif(16, 16)).expect("valid GIF fixture");
        for name in [None, Some("re:port.hta")] {
            let image =
                inspect_image_file(&path.to_string_lossy(), name, None).expect("valid GIF fixture");
            assert_eq!(image.name, "report.gif");
        }
    }

    #[test]
    fn image_labels_remove_hidden_format_characters() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shot.png");
        fs::write(&path, tiny_png(16, 16)).expect("write");
        let label = "hi\u{061c}\u{ad}\u{180e}\u{e0020}\u{e007f}\u{2067}there";
        let image =
            inspect_image_file(&path.to_string_lossy(), Some(label), Some(label)).expect("inspect");
        assert_eq!(image.name, "hithere.png");
        assert_eq!(image.caption.as_deref(), Some("hithere"));
    }

    #[test]
    fn sanitizes_untrusted_name_and_caption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shot.png");
        fs::write(&path, tiny_png(16, 16)).expect("write");
        let inspected = inspect_image_file(
            &path.to_string_lossy(),
            Some("../../evil\u{202E}name.png"),
            Some("hi\u{200B}\nthere"),
        )
        .expect("inspect");
        assert!(!inspected.name.contains('/'));
        assert!(!inspected.name.contains('\u{202E}'));
        assert_eq!(inspected.caption.as_deref(), Some("hithere"));
    }

    #[test]
    fn stores_and_reads_chunks_and_survives_source_deletion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("shot.png");
        let bytes = tiny_png(48, 32);
        fs::write(&src, &bytes).expect("write");
        let inspected = inspect_image_file(&src.to_string_lossy(), None, Some("cap")).expect("ok");
        let session_dir = dir.path().join("sess-1");
        store_session_image(&session_dir, &inspected).expect("store");
        fs::remove_file(&src).expect("delete original");

        let chunk1 =
            read_session_image_chunk(&session_dir, &inspected.image_id, 0, 10).expect("chunk 1");
        assert!(chunk1.has_more);
        assert_eq!(chunk1.byte_len, bytes.len() as u64);
        let chunk2 =
            read_session_image_chunk(&session_dir, &inspected.image_id, 10, 1024).expect("chunk 2");
        assert!(!chunk2.has_more);
        let mut rebuilt = base64::engine::general_purpose::STANDARD
            .decode(chunk1.data_base64)
            .expect("b64");
        rebuilt.extend(
            base64::engine::general_purpose::STANDARD
                .decode(chunk2.data_base64)
                .expect("b64"),
        );
        assert_eq!(rebuilt, bytes);

        assert!(matches!(
            read_session_image_chunk(&session_dir, "../escape", 0, 16),
            Err(ImageError::InvalidId)
        ));
    }
}
