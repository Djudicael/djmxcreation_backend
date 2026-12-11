use crate::error::error::Error;

/// Sanitise a user-supplied file name received from a multipart upload.
///
/// Rejects names that contain path traversal sequences or other dangerous
/// characters that could be used to escape the intended storage prefix.
pub fn validate_file_name(name: &str) -> Result<&str, Error> {
    if name.is_empty() {
        return Err(Error::BadRequest("file name must not be empty".to_string()));
    }

    if name.contains("..") || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(Error::BadRequest(
            "file name contains invalid characters".to_string(),
        ));
    }

    Ok(name)
}

/// Detect supported image formats from their file signature (magic bytes).
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && bytes[8..bytes.len().min(32)]
            .windows(4)
            .any(|w| w == b"avif" || w == b"avis")
    {
        return Some("image/avif");
    }
    None
}

/// Detect supported image or video formats from their file signature (magic bytes).
pub fn detect_media_mime(bytes: &[u8]) -> Option<&'static str> {
    if let Some(mime) = detect_image_mime(bytes) {
        return Some(mime);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some("video/mp4");
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("video/webm");
    }
    None
}

/// Maximum page size allowed for paginated queries.
const MAX_PAGE_SIZE: i64 = 100;

/// Validate pagination parameters from query strings.
pub fn validate_pagination(page: i64, size: i64) -> Result<(), Error> {
    if page < 1 {
        return Err(Error::BadRequest("page must be greater than 0".to_string()));
    }
    if !(1..=MAX_PAGE_SIZE).contains(&size) {
        return Err(Error::BadRequest(format!(
            "size must be between 1 and {MAX_PAGE_SIZE}"
        )));
    }
    if page
        .checked_sub(1)
        .and_then(|p| p.checked_mul(size))
        .is_none()
    {
        return Err(Error::BadRequest("page number is too large".to_string()));
    }
    Ok(())
}
