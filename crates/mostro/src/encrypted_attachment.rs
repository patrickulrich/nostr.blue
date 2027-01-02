//! Mostro chat attachment encryption — spec-compatible format.
//!
//! Phase 5.1 (C7): migrated from nostr.blue's bespoke format to the
//! wire format used by the reference CLI, client and mobile implementations:
//!
//! - **Nonce encoding**: hex (24 chars = 12 bytes). Was base64.
//! - **Blob layout**: `[nonce(12) || ciphertext(N) || tag(16)]` uploaded as
//!   a single blob. The nonce is extracted from the first 12 bytes on
//!   decrypt — the `nonce` field in `AttachmentMeta` is redundant for
//!   spec-format blobs but still required for legacy nostr.blue blobs.
//!   Was: nonce-less blob + nonce in JSON.
//! - **Key derivation**: raw ECDH shared secret (no domain-separation hash).
//!   Was: SHA-256("mostro-chat-attachment-key-v1" || shared_secret).
//!
//! See `mostro-cli/src/util/messaging.rs` and `mostro/mobile/lib/services/
//! encryption_service.dart` for the reference implementations.

use chacha20poly1305::{
    aead::Aead, ChaCha20Poly1305, KeyInit, Nonce,
};
use base64::Engine;

pub const NONCE_SIZE: usize = 12;
pub const TAG_SIZE: usize = 16; // ChaCha20-Poly1305 auth tag

/// Maximum encrypted chat attachment plaintext size (25 MiB, matching the protocol standard).
pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
const MAX_FILE_SIZE: usize = MAX_ATTACHMENT_BYTES;

/// Maximum encrypted Blossom blob size (`MAX_ATTACHMENT_BYTES + NONCE_SIZE + TAG_SIZE`).
pub const MAX_ENCRYPTED_BLOB_BYTES: usize = MAX_ATTACHMENT_BYTES + NONCE_SIZE + TAG_SIZE;

/// Safe inline raster image MIME allowlist (strictly excludes `image/svg+xml`).
pub fn is_safe_inline_image_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

/// Spec-compatible attachment metadata carried inside the chat text
/// message as JSON. Matches the format used by the reference CLI, client and
/// mostro/mobile for cross-client interop.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AttachmentMeta {
    /// Discriminator: `"file_encrypted"` or `"image_encrypted"`.
    #[serde(rename = "type")]
    pub kind: AttachmentKind,
    /// Blossom blob URL of the encrypted blob.
    #[serde(rename = "blossom_url", alias = "url")]
    pub blossom_url: String,
    /// 24-char hex encoding of the 12-byte nonce (optional in spec-format blobs
    /// where the nonce is prepended to the encrypted payload).
    #[serde(default)]
    pub nonce: String,
    /// Original (plaintext) MIME type.
    #[serde(default = "default_attachment_mime")]
    pub mime_type: String,
    /// Original (plaintext) file size in bytes.
    #[serde(default, rename = "original_size", alias = "size")]
    pub original_size: u64,
    /// Optional per-attachment 32-byte base64 key override (used by admin/observer
    /// attachments so read-only `K_conv` observers can still decrypt attached files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Original filename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// Encrypted blob size in bytes (original_size + TAG_SIZE + NONCE_SIZE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_size: Option<u64>,
    /// Category: `"document"`, `"image"`, etc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_type: Option<String>,
    /// Image width in pixels (images only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Image height in pixels (images only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Attachment type discriminator matching the reference clients.
fn default_attachment_mime() -> String {
    "application/octet-stream".to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttachmentKind {
    #[serde(rename = "file_encrypted")]
    File,
    #[serde(rename = "image_encrypted")]
    Image,
}

/// Encrypt attachment data using ChaCha20-Poly1305 with the raw ECDH
/// shared secret as the key.
///
/// Returns a single blob: `[nonce(12) || ciphertext(N) || tag(16)]`.
/// The nonce is prepended so the blob is self-contained — the recipient
/// extracts it from the first 12 bytes on decrypt.
pub fn encrypt_attachment(data: &[u8], key: &[u8; 32]) -> Result<(Vec<u8>, [u8; NONCE_SIZE]), String> {
    if data.len() > MAX_FILE_SIZE {
        return Err(format!(
            "File too large: {} bytes (max {} bytes)",
            data.len(),
            MAX_FILE_SIZE
        ));
    }

    // Generate a random 12-byte nonce.
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce_bytes);

    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| format!("cipher init failed: {e}"))?;
    let nonce = Nonce::from_slice(&nonce_bytes);

    // encrypt() appends the 16-byte Poly1305 auth tag to the ciphertext.
    let ciphertext = cipher
        .encrypt(nonce, data)
        .map_err(|e| format!("encryption failed: {e}"))?;

    // Build the spec blob: nonce(12) || ciphertext(N) || tag(16)
    let mut blob = Vec::with_capacity(NONCE_SIZE + ciphertext.len());
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ciphertext);

    Ok((blob, nonce_bytes))
}

/// Decrypt a spec-format attachment blob.
///
/// Expects: `[nonce(12) || ciphertext(N) || tag(16)]`. Extracts the nonce
/// from the first 12 bytes, then decrypts the remaining bytes.
///
/// Also supports legacy nostr.blue blobs that lack the leading nonce —
/// in that case, the caller must supply the nonce separately (see
/// `decrypt_attachment_legacy`). Detection is based on blob length: if
/// `blob.len() > 12 + 16` and the first 12 bytes don't look like a
/// valid nonce prefix, the function returns an error and the caller can
/// try the legacy path.
pub fn decrypt_attachment(blob: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, String> {
    if blob.len() < NONCE_SIZE + TAG_SIZE {
        return Err(format!(
            "blob too short: {} bytes (min {} for nonce + tag)",
            blob.len(),
            NONCE_SIZE + TAG_SIZE
        ));
    }

    // Extract nonce from the first 12 bytes.
    let nonce_bytes: [u8; NONCE_SIZE] = blob[..NONCE_SIZE]
        .try_into()
        .map_err(|_| "nonce extraction failed".to_string())?;
    let ciphertext = &blob[NONCE_SIZE..];

    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| format!("cipher init failed: {e}"))?;
    let nonce = Nonce::from_slice(&nonce_bytes);

    cipher
        .decrypt(nonce, ciphertext)
        .map_err(|e| format!("decryption failed: {e}"))
}

/// Decrypt a legacy nostr.blue blob (no leading nonce) using an
/// explicitly-supplied nonce. Kept for backward compat during the
/// migration window.
pub fn decrypt_attachment_legacy(
    ciphertext: &[u8],
    nonce: &[u8; NONCE_SIZE],
    key: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| format!("cipher init failed: {e}"))?;
    let nonce = Nonce::from_slice(nonce);
    cipher
        .decrypt(nonce, ciphertext)
        .map_err(|e| format!("legacy decryption failed: {e}"))
}

/// Phase 5.1 (C7): return the raw ECDH shared secret as the key.
///
/// Previously this applied a domain-separation hash
/// (`SHA-256("mostro-chat-attachment-key-v1" || shared_secret)`), which
/// was incompatible with the reference CLI/client/mobile. The spec uses the
/// raw ECDH shared secret directly.
pub fn attachment_key_from_shared_secret(secret: &[u8; 32]) -> [u8; 32] {
    *secret
}

/// Encode a 12-byte nonce as a 24-char hex string (spec format).
pub fn encode_nonce(nonce: &[u8; NONCE_SIZE]) -> String {
    hex::encode(nonce)
}

impl AttachmentMeta {
    /// Parse the optional per-attachment base64-encoded 32-byte key override.
    pub fn parse_key_override(&self) -> Result<Option<[u8; 32]>, String> {
        let Some(ref raw) = self.key else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
            .map_err(|e| format!("invalid attachment base64 key: {e}"))?;
        if bytes.len() != 32 {
            return Err(format!(
                "attachment key override must decode to 32 bytes, got {}",
                bytes.len()
            ));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&bytes);
        Ok(Some(arr))
    }

    /// Parse the nonce field as a 12-byte array.
    ///
    /// Tries hex first (spec format, 24 chars). Falls back to base64
    /// (legacy nostr.blue format) for backward compat.
    pub fn parse_nonce(&self) -> Result<[u8; NONCE_SIZE], String> {
        // Spec: hex-encoded 24 chars.
        if let Ok(bytes) = hex::decode(&self.nonce)
            && bytes.len() == NONCE_SIZE {
                let mut arr = [0u8; NONCE_SIZE];
                arr.copy_from_slice(&bytes);
                return Ok(arr);
            }

        // Legacy: base64-encoded 16 chars.
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&self.nonce)
            && bytes.len() == NONCE_SIZE {
                let mut arr = [0u8; NONCE_SIZE];
                arr.copy_from_slice(&bytes);
                return Ok(arr);
            }

        Err(format!(
            "nonce must be 24 hex chars or base64 of 12 bytes, got {:?}",
            self.nonce
        ))
    }

    /// Classify the attachment as image or file based on MIME type.
    pub fn classify(mime_type: &str) -> AttachmentKind {
        if mime_type.starts_with("image/") {
            AttachmentKind::Image
        } else {
            AttachmentKind::File
        }
    }

    /// Human-readable file type label.
    pub fn file_type_label(mime_type: &str) -> &'static str {
        if mime_type.starts_with("image/") {
            "image"
        } else if mime_type.starts_with("video/") {
            "video"
        } else if mime_type.starts_with("audio/") {
            "audio"
        } else {
            "document"
        }
    }
}

/// Validated attachment metadata extracted from file bytes before encrypting/uploading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentInspection {
    pub mime_type: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Validate a chat attachment's size, extension, magic bytes, and (for images)
/// extract pixel dimensions so Mostro Mobile `image_encrypted` renders cleanly.
pub fn validate_and_inspect_attachment(
    filename: &str,
    declared_mime: &str,
    bytes: &[u8],
) -> Result<AttachmentInspection, String> {
    if bytes.is_empty() {
        return Err("Cannot send an empty file.".to_string());
    }
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "File is too large ({:.1} MB; maximum is {} MB).",
            bytes.len() as f64 / (1024.0 * 1024.0),
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }

    let ext = filename
        .rsplit('.')
        .next()
        .filter(|_| filename.contains('.'))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // 1. PNG
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w == 0 || h == 0 {
            return Err("Invalid PNG image dimensions.".to_string());
        }
        return Ok(AttachmentInspection {
            mime_type: "image/png".to_string(),
            width: Some(w),
            height: Some(h),
        });
    }

    // 2. JPEG
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        let dims = parse_jpeg_dimensions(bytes);
        return Ok(AttachmentInspection {
            mime_type: "image/jpeg".to_string(),
            width: dims.map(|(w, _)| w),
            height: dims.map(|(_, h)| h),
        });
    }

    // 3. GIF (GIF87a / GIF89a)
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Ok(AttachmentInspection {
            mime_type: "image/gif".to_string(),
            width: (w > 0).then_some(w),
            height: (h > 0).then_some(h),
        });
    }

    // 4. WebP (RIFF....WEBP)
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let dims = parse_webp_dimensions(bytes);
        return Ok(AttachmentInspection {
            mime_type: "image/webp".to_string(),
            width: dims.map(|(w, _)| w),
            height: dims.map(|(_, h)| h),
        });
    }

    // 5. PDF
    if bytes.len() >= 5 && &bytes[..5] == b"%PDF-" {
        return Ok(AttachmentInspection {
            mime_type: "application/pdf".to_string(),
            width: None,
            height: None,
        });
    }

    // 6. Plain text / receipt formats (extension allowlist + valid UTF-8)
    if matches!(ext.as_str(), "txt" | "csv" | "json") && std::str::from_utf8(bytes).is_ok() {
        let mime = match ext.as_str() {
            "csv" => "text/csv",
            "json" => "application/json",
            _ => "text/plain",
        };
        return Ok(AttachmentInspection {
            mime_type: mime.to_string(),
            width: None,
            height: None,
        });
    }

    // Reject spoofed/unsupported image or executable files cleanly.
    if declared_mime.starts_with("image/")
        || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "pdf")
    {
        return Err(
            "File content does not match a valid PNG, JPEG, GIF, WebP, or PDF header."
                .to_string(),
        );
    }

    Err(
        "Unsupported file type. Allowed formats: PNG, JPEG, WebP, GIF, PDF, TXT, CSV, JSON."
            .to_string(),
    )
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        // Standalone markers with no length field.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        // SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) && seg_len >= 7
        {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
            return None;
        }
        i += seg_len;
    }
    None
}

fn parse_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 30 {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" if bytes.len() >= 30 => {
            let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            Some((w, h))
        }
        b"VP8 " if bytes.len() >= 30 && &bytes[23..26] == b"\x9d\x01\x2a" => {
            let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
            let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
            (w > 0 && h > 0).then_some((w, h))
        }
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2F => {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypt_decrypt_roundtrip_spec_format() {
        let key = [0x42u8; 32];
        let plaintext = b"Hello Mostro attachment encryption!";
        let (blob, nonce) = encrypt_attachment(plaintext, &key).unwrap();

        // Spec: blob must start with the nonce.
        assert_eq!(&blob[..NONCE_SIZE], &nonce);
        // Blob must be nonce + ciphertext + tag.
        assert_eq!(blob.len(), NONCE_SIZE + plaintext.len() + TAG_SIZE);

        // Decrypt must recover the original.
        let recovered = decrypt_attachment(&blob, &key).unwrap();
        assert_eq!(recovered, plaintext);
    }

    #[test]
    fn test_decrypt_rejects_short_blob() {
        let key = [0x42u8; 32];
        let short_blob = vec![0u8; 10]; // Too short.
        assert!(decrypt_attachment(&short_blob, &key).is_err());
    }

    #[test]
    fn test_wrong_key_fails() {
        let key_a = [0x42u8; 32];
        let key_b = [0x99u8; 32];
        let (blob, _) = encrypt_attachment(b"secret", &key_a).unwrap();
        assert!(decrypt_attachment(&blob, &key_b).is_err());
    }

    #[test]
    fn test_encode_nonce_is_hex() {
        let nonce = [0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01];
        let encoded = encode_nonce(&nonce);
        assert_eq!(encoded.len(), 24, "hex nonce must be 24 chars");
        assert!(encoded.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_parse_nonce_hex_spec_format() {
        let nonce = [0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01];
        let meta = AttachmentMeta {
            kind: AttachmentKind::File,
            blossom_url: "https://blossom.test/blob".to_string(),
            nonce: encode_nonce(&nonce),
            mime_type: "application/pdf".to_string(),
            original_size: 100,
            key: None,
            filename: None,
            encrypted_size: None,
            file_type: None,
            width: None,
            height: None,
        };
        let parsed = meta.parse_nonce().unwrap();
        assert_eq!(parsed, nonce);
    }

    #[test]
    fn test_parse_nonce_legacy_base64() {
        let nonce = [0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01];
        let legacy_encoded = base64::engine::general_purpose::STANDARD.encode(nonce);
        let meta = AttachmentMeta {
            kind: AttachmentKind::File,
            blossom_url: "https://blossom.test/blob".to_string(),
            nonce: legacy_encoded,
            mime_type: "application/pdf".to_string(),
            original_size: 100,
            key: None,
            filename: None,
            encrypted_size: None,
            file_type: None,
            width: None,
            height: None,
        };
        let parsed = meta.parse_nonce().unwrap();
        assert_eq!(parsed, nonce);
    }

    #[test]
    fn test_attachment_key_is_raw_secret() {
        let secret = [0x42u8; 32];
        let key = attachment_key_from_shared_secret(&secret);
        assert_eq!(key, secret, "key must be the raw ECDH shared secret");
    }

    #[test]
    fn test_classify_mime_types() {
        assert_eq!(AttachmentMeta::classify("image/png"), AttachmentKind::Image);
        assert_eq!(AttachmentMeta::classify("application/pdf"), AttachmentKind::File);
        assert_eq!(AttachmentMeta::classify("text/plain"), AttachmentKind::File);
    }

    #[test]
    fn test_attachment_meta_serde_roundtrip() {
        let meta = AttachmentMeta {
            kind: AttachmentKind::Image,
            blossom_url: "https://blossom.test/x".to_string(),
            nonce: "abcdef0123456789abcdef0123456789abcdef0123456789".to_string()[..24].to_string(),
            mime_type: "image/png".to_string(),
            original_size: 12345,
            key: None,
            filename: Some("photo.png".to_string()),
            encrypted_size: Some(12373),
            file_type: Some("image".to_string()),
            width: Some(800),
            height: Some(600),
        };
        let json = serde_json::to_string(&meta).unwrap();
        assert!(json.contains("\"type\":\"image_encrypted\""));
        assert!(json.contains("\"blossom_url\""));
        assert!(json.contains("\"original_size\""));
        let parsed: AttachmentMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.kind, AttachmentKind::Image);
        assert_eq!(parsed.blossom_url, meta.blossom_url);
    }

    #[test]
    fn test_attachment_meta_legacy_url_alias() {
        // Old nostr.blue format used "url" instead of "blossom_url".
        let legacy_json = r#"{"type":"file_encrypted","url":"https://x.test/b","nonce":"abcdef","mime_type":"text/plain","original_size":10}"#;
        let parsed: AttachmentMeta = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.blossom_url, "https://x.test/b");
    }

    #[test]
    fn test_attachment_meta_legacy_size_alias() {
        // Old nostr.blue format used "size" instead of "original_size".
        let legacy_json = r#"{"type":"file_encrypted","blossom_url":"https://x.test/b","nonce":"abcdef","mime_type":"text/plain","size":999}"#;
        let parsed: AttachmentMeta = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.original_size, 999);
    }

    #[test]
    fn test_attachment_meta_minimal_interop_and_key_override() {
        let raw_key = [0x7au8; 32];
        let b64_key = base64::engine::general_purpose::STANDARD.encode(raw_key);
        // Minimal JSON omitting nonce, mime_type, and original_size (other clients).
        let json = format!(
            r#"{{"type":"image_encrypted","blossom_url":"blossom://{}","key":"{b64_key}"}}"#,
            "aa".repeat(32)
        );
        let parsed: AttachmentMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.kind, AttachmentKind::Image);
        assert_eq!(parsed.nonce, "");
        assert_eq!(parsed.mime_type, "application/octet-stream");
        assert_eq!(parsed.original_size, 0);
        assert_eq!(parsed.parse_key_override().unwrap(), Some(raw_key));
        assert_eq!(MAX_ATTACHMENT_BYTES, 25 * 1024 * 1024);
    }

    #[test]
    fn test_validate_and_inspect_attachment_formats_and_rejections() {
        // Empty rejected
        assert!(validate_and_inspect_attachment("a.png", "image/png", &[]).is_err());
        // Spoofed PNG rejected
        assert!(validate_and_inspect_attachment("fake.png", "image/png", b"not a png").is_err());
        // Unsupported executable rejected
        assert!(validate_and_inspect_attachment("bad.exe", "application/octet-stream", b"MZ1234").is_err());

        // Valid PNG header with 320x240 IHDR
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&240u32.to_be_bytes());
        let insp = validate_and_inspect_attachment("shot.png", "image/png", &png).unwrap();
        assert_eq!(insp.mime_type, "image/png");
        assert_eq!(insp.width, Some(320));
        assert_eq!(insp.height, Some(240));

        // Valid GIF header with 64x32
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&64u16.to_le_bytes());
        gif.extend_from_slice(&32u16.to_le_bytes());
        let insp = validate_and_inspect_attachment("anim.gif", "image/gif", &gif).unwrap();
        assert_eq!(insp.mime_type, "image/gif");
        assert_eq!(insp.width, Some(64));
        assert_eq!(insp.height, Some(32));

        // Valid PDF
        let insp = validate_and_inspect_attachment("receipt.pdf", "application/pdf", b"%PDF-1.7\n").unwrap();
        assert_eq!(insp.mime_type, "application/pdf");
        assert_eq!(insp.width, None);

        // Valid UTF-8 CSV
        let insp = validate_and_inspect_attachment("log.csv", "text/csv", b"a,b\n1,2\n").unwrap();
        assert_eq!(insp.mime_type, "text/csv");
    }

    #[test]
    fn test_attachment_size_cap_and_safe_inline_mime_allowlist() {
        assert_eq!(MAX_ATTACHMENT_BYTES, 25 * 1024 * 1024);
        assert_eq!(MAX_FILE_SIZE, MAX_ATTACHMENT_BYTES);
        assert_eq!(MAX_ENCRYPTED_BLOB_BYTES, MAX_ATTACHMENT_BYTES + NONCE_SIZE + TAG_SIZE);

        // Oversized payload (> 25 MiB) must be rejected by both validator and encryptor.
        let oversized = vec![b'a'; MAX_ATTACHMENT_BYTES + 1];
        assert!(validate_and_inspect_attachment("big.txt", "text/plain", &oversized).is_err());
        let key = [0x11u8; 32];
        assert!(encrypt_attachment(&oversized, &key).is_err());

        // Safe inline raster image MIME allowlist: strictly excludes SVG and non-images.
        assert!(is_safe_inline_image_mime("image/png"));
        assert!(is_safe_inline_image_mime("IMAGE/JPEG"));
        assert!(is_safe_inline_image_mime(" image/webp "));
        assert!(is_safe_inline_image_mime("image/gif"));
        assert!(!is_safe_inline_image_mime("image/svg+xml"));
        assert!(!is_safe_inline_image_mime("image/svg+xml; charset=utf-8"));
        assert!(!is_safe_inline_image_mime("application/pdf"));
        assert!(!is_safe_inline_image_mime("text/html"));
    }
}
