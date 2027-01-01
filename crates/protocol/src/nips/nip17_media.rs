//! NIP-17 kind-15 encrypted direct message file attachments (AES-GCM).
//!
//! Wire format per NIP-17:
//! - Rumor kind: `15` (`Kind::Custom(15)`)
//! - `content`: HTTPS URL of the encrypted ciphertext blob
//! - Required tags:
//!   - `["file-type", "<mime>"]`
//!   - `["encryption-algorithm", "aes-gcm"]`
//!   - `["decryption-key", "<hex 32-byte key>"]`
//!   - `["decryption-nonce", "<hex 12-byte or 16-byte nonce>"]`
//!   - `["x", "<hex sha256 of ciphertext>"]`
//! - Optional tags: `ox` (plaintext sha256), `size`, `dim`, `blurhash`, `thumbhash`,
//!   `alt`, `fallback` (validated `https://` mirrors), `summary`, `waveform`
//!   (space-separated integers normalized `0..=100`), `filename` / `name` (sanitized basename)

use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, AesGcm, Nonce};
use nostr::event::{Tag, Tags};
use rand::RngCore;
use sha2::{Digest, Sha256};

/// NIP-17 encrypted file message rumor kind.
pub const KIND_ENCRYPTED_FILE_MESSAGE: u16 = 15;
/// Maximum number of fallback mirror URLs parsed/emitted for a kind-15 attachment.
pub const MAX_NIP17_FALLBACK_URLS: usize = 16;
/// Maximum number of waveform amplitude samples parsed/emitted for a kind-15 audio attachment.
pub const MAX_NIP17_WAVEFORM_SAMPLES: usize = 256;
/// Maximum character length for a sanitized kind-15 download filename.
pub const MAX_NIP17_FILENAME_CHARS: usize = 128;

/// Parsed metadata for a NIP-17 kind-15 encrypted media rumor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nip17FileAttachment {
    /// URL pointing to the encrypted file blob.
    pub url: String,
    /// Original MIME type (e.g. `image/jpeg`, `video/mp4`, `audio/mpeg`).
    pub file_type: String,
    /// Encryption algorithm tag (must be `"aes-gcm"`).
    pub encryption_algorithm: String,
    /// Hex-encoded 32-byte AES-256 key.
    pub decryption_key: String,
    /// Hex-encoded 12-byte (or 16-byte) AES-GCM nonce.
    pub decryption_nonce: String,
    /// Optional hex SHA-256 of the encrypted ciphertext (`x` tag).
    pub ciphertext_sha256: Option<String>,
    /// Optional hex SHA-256 of the original plaintext (`ox` tag).
    pub plaintext_sha256: Option<String>,
    /// Optional plaintext byte size (`size` tag).
    pub size: Option<u64>,
    /// Optional dimensions `WxH` (`dim` tag).
    pub dim: Option<String>,
    /// Optional BlurHash placeholder (`blurhash` tag).
    pub blurhash: Option<String>,
    /// Optional ThumbHash placeholder (`thumbhash` tag).
    pub thumbhash: Option<String>,
    /// Optional accessibility description / caption (`alt` tag).
    pub alt: Option<String>,
    /// Optional validated public `https://` fallback mirror URLs (`fallback` tags).
    pub fallback: Vec<String>,
    /// Optional short summary / caption (`summary` tag).
    pub summary: Option<String>,
    /// Optional normalized (`0..=100`) audio amplitude samples (`waveform` tag).
    pub waveform: Vec<u8>,
    /// Optional sanitized basename for safe file downloads (`filename` or `name` tag).
    pub filename: Option<String>,
}

/// Optional rich metadata tags emitted on outgoing NIP-17 kind-15 file rumors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nip17FileTagOptions<'a> {
    pub dim: Option<&'a str>,
    pub blurhash: Option<&'a str>,
    pub thumbhash: Option<&'a str>,
    pub alt: Option<&'a str>,
    pub fallback: &'a [String],
    pub summary: Option<&'a str>,
    pub waveform: &'a [u8],
    pub filename: Option<&'a str>,
}

/// Encrypted payload ready for upload + tag emission in a kind-15 rumor.
#[derive(Clone, Debug)]
pub struct EncryptedNip17File {
    pub ciphertext: Vec<u8>,
    pub decryption_key_hex: String,
    pub decryption_nonce_hex: String,
    pub ciphertext_sha256_hex: String,
    pub plaintext_sha256_hex: String,
    pub size: u64,
}

fn tag_first(tags: &Tags, name: &str) -> Option<String> {
    tags.iter()
        .find(|t| t.kind() == name)
        .and_then(|t| t.content())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

fn tag_first_trimmed(tags: &Tags, name: &str) -> Option<String> {
    tags.iter()
        .find(|t| t.kind() == name)
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Validate a NIP-17 kind-15 `fallback` mirror URL: must be a public `https://`
/// URL with no embedded credentials or private/loopback host (SSRF-safe).
pub fn is_valid_nip17_fallback_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && crate::validation::is_public_media_url(trimmed)
}

/// Parse space-separated audio waveform integers, normalizing each sample into
/// `0..=100`, ignoring non-integer tokens, and capping length to
/// [`MAX_NIP17_WAVEFORM_SAMPLES`].
pub fn parse_nip17_waveform(raw: &str) -> Vec<u8> {
    raw.split_whitespace()
        .filter_map(|tok| tok.parse::<i64>().ok())
        .map(|v| v.clamp(0, 100) as u8)
        .take(MAX_NIP17_WAVEFORM_SAMPLES)
        .collect()
}

/// Format audio waveform amplitude samples as a space-separated string of
/// integers clamped to `0..=100` (bounded to [`MAX_NIP17_WAVEFORM_SAMPLES`]).
pub fn format_nip17_waveform(samples: &[u8]) -> String {
    samples
        .iter()
        .take(MAX_NIP17_WAVEFORM_SAMPLES)
        .map(|&v| v.min(100).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Sanitize an untrusted NIP-17 `filename` / `name` tag into a safe download
/// basename: strips control & Unicode bidi-override characters, removes Unix
/// and Windows path separators/prefixes (taking the final basename segment),
/// rejects `.` / `..` traversal names, strips leading dots and trailing
/// dots/spaces, replaces reserved filesystem punctuation with `_`, and bounds
/// length to [`MAX_NIP17_FILENAME_CHARS`] while preserving file extensions.
pub fn sanitize_nip17_filename(raw: &str) -> Option<String> {
    let stripped: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_control(c))
        .collect();
    let last_segment = stripped
        .split(['/', '\\'])
        .map(str::trim)
        .rfind(|seg| !seg.is_empty())?;
    if last_segment == "." || last_segment == ".." {
        return None;
    }
    let cleaned_chars: String = last_segment
        .chars()
        .map(|c| match c {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned_chars
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
        .trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let char_count = trimmed.chars().count();
    if char_count <= MAX_NIP17_FILENAME_CHARS {
        return Some(trimmed.to_string());
    }
    // Preserve short extension (e.g. `.pdf`, `.png`) when truncating long names.
    if let Some(dot_idx) = trimmed.rfind('.') {
        let stem = &trimmed[..dot_idx];
        let ext = &trimmed[dot_idx..]; // includes '.'
        let ext_chars = ext.chars().count();
        if !stem.is_empty() && (2..=17).contains(&ext_chars) && ext_chars < MAX_NIP17_FILENAME_CHARS
        {
            let stem_budget = MAX_NIP17_FILENAME_CHARS - ext_chars;
            let truncated_stem: String = stem.chars().take(stem_budget).collect();
            let candidate = format!("{}{}", truncated_stem.trim_end(), ext);
            if !candidate.is_empty() && candidate != "." && candidate != ".." {
                return Some(candidate);
            }
        }
    }
    let truncated: String = trimmed.chars().take(MAX_NIP17_FILENAME_CHARS).collect();
    let truncated = truncated
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
        .trim();
    if truncated.is_empty() || truncated == "." || truncated == ".." {
        None
    } else {
        Some(truncated.to_string())
    }
}

fn parse_waveform_from_tags(tags: &Tags) -> Vec<u8> {
    let Some(tag) = tags.iter().find(|t| t.kind() == "waveform") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for piece in tag.as_slice().iter().skip(1) {
        for sample in parse_nip17_waveform(piece) {
            if out.len() >= MAX_NIP17_WAVEFORM_SAMPLES {
                return out;
            }
            out.push(sample);
        }
    }
    out
}

fn parse_fallback_urls_from_tags(tags: &Tags, primary_url: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for tag in tags.iter().filter(|t| t.kind() == "fallback") {
        let Some(raw) = tag.content().map(str::trim) else {
            continue;
        };
        if !is_valid_nip17_fallback_url(raw) || raw == primary_url {
            continue;
        }
        if !urls.iter().any(|u: &String| u == raw) {
            urls.push(raw.to_string());
            if urls.len() >= MAX_NIP17_FALLBACK_URLS {
                break;
            }
        }
    }
    urls
}

/// Parse a kind-15 rumor's URL and encryption metadata tags.
///
/// Per NIP-17, requires `file-type`, `encryption-algorithm` (`aes-gcm`),
/// `decryption-key`, and `decryption-nonce`. The `x` (ciphertext SHA-256) tag is
/// optional when omitted (since AES-GCM authenticates ciphertext integrity on
/// decrypt), but any present `x` tag MUST be a valid 64-char hex digest (and
/// conflicting duplicate `x` tags are rejected fail-closed).
pub fn parse_nip17_file_attachment(content: &str, tags: &Tags) -> Option<Nip17FileAttachment> {
    let url = content.trim().to_string();
    if url.is_empty() {
        return None;
    }
    let file_type = tag_first(tags, "file-type")?;
    let encryption_algorithm = tag_first(tags, "encryption-algorithm")?;
    if !encryption_algorithm.eq_ignore_ascii_case("aes-gcm") {
        return None;
    }
    let decryption_key = tag_first(tags, "decryption-key")?;
    let decryption_nonce = tag_first(tags, "decryption-nonce")?;
    let mut ciphertext_sha256: Option<String> = None;
    for tag in tags.iter().filter(|t| t.kind() == "x") {
        let raw = tag.content().map(str::trim).unwrap_or("");
        if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let norm = raw.to_ascii_lowercase();
        if let Some(ref prev) = ciphertext_sha256
            && prev != &norm
        {
            return None;
        }
        ciphertext_sha256 = Some(norm);
    }
    let plaintext_sha256 = tag_first(tags, "ox");
    let size = tag_first(tags, "size").and_then(|s| s.parse::<u64>().ok());
    let dim = tag_first(tags, "dim");
    let blurhash = tag_first(tags, "blurhash");
    let thumbhash = tag_first(tags, "thumbhash");
    let alt = tag_first_trimmed(tags, "alt");
    let fallback = parse_fallback_urls_from_tags(tags, &url);
    let summary = tag_first_trimmed(tags, "summary");
    let waveform = parse_waveform_from_tags(tags);
    let filename = tag_first(tags, "filename")
        .or_else(|| tag_first(tags, "name"))
        .and_then(|raw| sanitize_nip17_filename(&raw));
    Some(Nip17FileAttachment {
        url,
        file_type,
        encryption_algorithm,
        decryption_key,
        decryption_nonce,
        ciphertext_sha256,
        plaintext_sha256,
        size,
        dim,
        blurhash,
        thumbhash,
        alt,
        fallback,
        summary,
        waveform,
        filename,
    })
}

/// Build the NIP-17 kind-15 metadata tags for an uploaded encrypted attachment.
#[cfg(test)]
pub fn build_nip17_file_tags(
    file_type: &str,
    encrypted: &EncryptedNip17File,
    dim: Option<&str>,
    blurhash: Option<&str>,
) -> Vec<Tag> {
    build_nip17_file_tags_with_thumbhash(file_type, encrypted, dim, blurhash, None)
}

/// Build NIP-17 kind-15 metadata tags including optional `thumbhash` placeholder.
pub fn build_nip17_file_tags_with_thumbhash(
    file_type: &str,
    encrypted: &EncryptedNip17File,
    dim: Option<&str>,
    blurhash: Option<&str>,
    thumbhash: Option<&str>,
) -> Vec<Tag> {
    build_nip17_file_tags_with_options(
        file_type,
        encrypted,
        &Nip17FileTagOptions {
            dim,
            blurhash,
            thumbhash,
            ..Default::default()
        },
    )
}

/// Build NIP-17 kind-15 metadata tags including optional placeholders, `alt`,
/// `summary`, validated `https://` `fallback` URLs, normalized `waveform`
/// samples (`0..=100`), and sanitized `filename`.
pub fn build_nip17_file_tags_with_options(
    file_type: &str,
    encrypted: &EncryptedNip17File,
    options: &Nip17FileTagOptions<'_>,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("file-type", [file_type.to_string()]),
        Tag::custom("encryption-algorithm", ["aes-gcm".to_string()]),
        Tag::custom("decryption-key", [encrypted.decryption_key_hex.clone()]),
        Tag::custom("decryption-nonce", [encrypted.decryption_nonce_hex.clone()]),
        Tag::custom("x", [encrypted.ciphertext_sha256_hex.clone()]),
        Tag::custom("ox", [encrypted.plaintext_sha256_hex.clone()]),
        Tag::custom("size", [encrypted.size.to_string()]),
    ];
    if let Some(d) = options.dim.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("dim", [d.to_string()]));
    }
    if let Some(bh) = options.blurhash.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("blurhash", [bh.to_string()]));
    }
    if let Some(th) = options.thumbhash.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("thumbhash", [th.to_string()]));
    }
    if let Some(alt) = options.alt.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("alt", [alt.to_string()]));
    }
    if let Some(summary) = options.summary.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("summary", [summary.to_string()]));
    }
    let mut emitted_fallbacks: Vec<String> = Vec::new();
    for raw_url in options.fallback {
        let trimmed = raw_url.trim();
        if !is_valid_nip17_fallback_url(trimmed) {
            continue;
        }
        if !emitted_fallbacks.iter().any(|u| u == trimmed) {
            emitted_fallbacks.push(trimmed.to_string());
            tags.push(Tag::custom("fallback", [trimmed.to_string()]));
            if emitted_fallbacks.len() >= MAX_NIP17_FALLBACK_URLS {
                break;
            }
        }
    }
    if !options.waveform.is_empty() {
        let wf = format_nip17_waveform(options.waveform);
        if !wf.is_empty() {
            tags.push(Tag::custom("waveform", [wf]));
        }
    }
    if let Some(clean_name) = options.filename.and_then(sanitize_nip17_filename) {
        tags.push(Tag::custom("filename", [clean_name]));
    }
    tags
}

/// Encrypt plaintext file bytes using AES-256-GCM with a fresh random 32-byte
/// key and 12-byte nonce (standard NIP-17 / NIST SP 800-38D parameters).
pub fn encrypt_nip17_file(plaintext: &[u8]) -> Result<EncryptedNip17File, String> {
    let mut key = [0u8; 32];
    let mut nonce_bytes = [0u8; 12];
    let mut rng = rand::thread_rng();
    rng.fill_bytes(&mut key);
    rng.fill_bytes(&mut nonce_bytes);

    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| format!("Failed to initialize AES-256-GCM: {e}"))?;
    let ciphertext = cipher
        .encrypt(&Nonce::<U12>::from(nonce_bytes), plaintext)
        .map_err(|e| format!("AES-256-GCM encryption failed: {e}"))?;

    let plaintext_sha256_hex = hex::encode(Sha256::digest(plaintext));
    let ciphertext_sha256_hex = hex::encode(Sha256::digest(&ciphertext));

    Ok(EncryptedNip17File {
        ciphertext,
        decryption_key_hex: hex::encode(key),
        decryption_nonce_hex: hex::encode(nonce_bytes),
        ciphertext_sha256_hex,
        plaintext_sha256_hex,
        size: plaintext.len() as u64,
    })
}

/// Decrypt a NIP-17 kind-15 ciphertext blob, verifying `encryption-algorithm`,
/// optional `x` (ciphertext SHA-256), AES-GCM authentication tag, and optional
/// `ox` (plaintext SHA-256). Supports both standard 12-byte and legacy 16-byte
/// GCM nonces for ecosystem interoperability.
pub fn decrypt_nip17_file(
    ciphertext: &[u8],
    meta: &Nip17FileAttachment,
) -> Result<Vec<u8>, String> {
    if !meta.encryption_algorithm.eq_ignore_ascii_case("aes-gcm") {
        return Err(format!(
            "Unsupported encryption algorithm: {}",
            meta.encryption_algorithm
        ));
    }

    if let Some(ref expected_x) = meta.ciphertext_sha256 {
        let actual_x = hex::encode(Sha256::digest(ciphertext));
        if !actual_x.eq_ignore_ascii_case(expected_x) {
            return Err("Encrypted attachment SHA-256 (x) mismatch".to_string());
        }
    }

    let key = hex::decode(meta.decryption_key.trim())
        .map_err(|e| format!("Invalid decryption-key hex: {e}"))?;
    if key.len() != 32 {
        return Err(format!(
            "Invalid AES-256 key length: expected 32 bytes, got {}",
            key.len()
        ));
    }

    let nonce = hex::decode(meta.decryption_nonce.trim())
        .map_err(|e| format!("Invalid decryption-nonce hex: {e}"))?;

    let plaintext = match nonce.len() {
        12 => {
            let cipher = Aes256Gcm::new_from_slice(&key)
                .map_err(|e| format!("Failed to initialize AES-256-GCM: {e}"))?;
            let nonce_arr: [u8; 12] = nonce
                .try_into()
                .map_err(|_| "Invalid 12-byte AES-GCM nonce".to_string())?;
            cipher
                .decrypt(&Nonce::<U12>::from(nonce_arr), ciphertext)
                .map_err(|_| "AES-GCM decryption or authentication failed".to_string())?
        }
        16 => {
            let cipher = AesGcm::<aes_gcm::aes::Aes256, U16>::new_from_slice(&key)
                .map_err(|e| format!("Failed to initialize AES-256-GCM (16B nonce): {e}"))?;
            let nonce_arr: [u8; 16] = nonce
                .try_into()
                .map_err(|_| "Invalid 16-byte AES-GCM nonce".to_string())?;
            cipher
                .decrypt(&Nonce::<U16>::from(nonce_arr), ciphertext)
                .map_err(|_| "AES-GCM (16B nonce) decryption or authentication failed".to_string())?
        }
        n => {
            return Err(format!(
                "Unsupported AES-GCM nonce length: {n} bytes (expected 12 or 16)"
            ));
        }
    };

    if let Some(ref expected_ox) = meta.plaintext_sha256 {
        let actual_ox = hex::encode(Sha256::digest(&plaintext));
        if !actual_ox.eq_ignore_ascii_case(expected_ox) {
            return Err("Decrypted attachment SHA-256 (ox) mismatch".to_string());
        }
    }

    Ok(plaintext)
}

/// Generate a fresh CSPRNG 32-byte AES-256 key encoded as 64 lowercase hex chars.
pub fn generate_aes256_key_hex() -> String {
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    let mut rng = rand::thread_rng();
    rng.fill_bytes(&mut *key);
    hex::encode(*key)
}

/// Encrypt arbitrary bytes using AES-256-GCM with a caller-supplied 32-byte hex key
/// and a fresh random 12-byte nonce, returning `(nonce_hex, ciphertext)`.
pub fn encrypt_aes256_gcm_with_key_hex(
    key_hex: &str,
    plaintext: &[u8],
) -> Result<(String, Vec<u8>), String> {
    let raw = zeroize::Zeroizing::new(
        hex::decode(key_hex.trim()).map_err(|e| format!("Invalid AES-256 key hex: {e}"))?,
    );
    if raw.len() != 32 {
        return Err(format!("Expected 32-byte AES-256 key, got {}", raw.len()));
    }
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(&raw)
        .map_err(|e| format!("Failed to initialize AES-256-GCM: {e}"))?;
    let ciphertext = cipher
        .encrypt(&Nonce::<U12>::from(nonce_bytes), plaintext)
        .map_err(|e| format!("AES-256-GCM encryption failed: {e}"))?;
    Ok((hex::encode(nonce_bytes), ciphertext))
}

/// Decrypt bytes encrypted via [`encrypt_aes256_gcm_with_key_hex`].
pub fn decrypt_aes256_gcm_with_key_hex(
    key_hex: &str,
    nonce_hex: &str,
    ciphertext: &[u8],
) -> Result<Vec<u8>, String> {
    let raw = zeroize::Zeroizing::new(
        hex::decode(key_hex.trim()).map_err(|e| format!("Invalid AES-256 key hex: {e}"))?,
    );
    if raw.len() != 32 {
        return Err(format!("Expected 32-byte AES-256 key, got {}", raw.len()));
    }
    let nonce_vec =
        hex::decode(nonce_hex.trim()).map_err(|e| format!("Invalid AES-GCM nonce hex: {e}"))?;
    let nonce_arr: [u8; 12] = nonce_vec
        .try_into()
        .map_err(|_| "Expected 12-byte AES-GCM nonce".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(&raw)
        .map_err(|e| format!("Failed to initialize AES-256-GCM: {e}"))?;
    cipher
        .decrypt(&Nonce::<U12>::from(nonce_arr), ciphertext)
        .map_err(|_| "AES-256-GCM decryption or authentication failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_round_trip_and_hash_checks() {
        let payload = b"secret NIP-17 media bytes";
        let enc = encrypt_nip17_file(payload).expect("encrypts");
        let tags = Tags::from_list(build_nip17_file_tags(
            "image/png",
            &enc,
            Some("640x480"),
            Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
        ));
        let meta = parse_nip17_file_attachment("https://blossom.example/blob", &tags)
            .expect("parses tags");

        let decrypted = decrypt_nip17_file(&enc.ciphertext, &meta).expect("decrypts");
        assert_eq!(decrypted, payload);

        // Tampering ciphertext triggers `x` mismatch before decryption.
        let mut tampered = enc.ciphertext.clone();
        tampered[0] ^= 0xff;
        assert!(decrypt_nip17_file(&tampered, &meta).is_err());
    }

    #[test]
    fn decrypt_supports_16_byte_gcm_nonces() {
        let key = [0x42u8; 32];
        let nonce16 = [0x11u8; 16];
        let cipher = AesGcm::<aes_gcm::aes::Aes256, U16>::new_from_slice(&key).unwrap();
        let ct = cipher
            .encrypt(&Nonce::<U16>::from(nonce16), b"hello 16B".as_ref())
            .unwrap();
        let meta = Nip17FileAttachment {
            url: "https://example.com/a".to_string(),
            file_type: "image/jpeg".to_string(),
            encryption_algorithm: "aes-gcm".to_string(),
            decryption_key: hex::encode(key),
            decryption_nonce: hex::encode(nonce16),
            ..Default::default()
        };
        let pt = decrypt_nip17_file(&ct, &meta).expect("decrypts 16-byte nonce");
        assert_eq!(pt, b"hello 16B");
    }

    #[test]
    fn parse_nip17_file_attachment_accepts_missing_x_and_rejects_malformed_x() {
        let payload = b"abc-authenticated-by-gcm";
        let enc = encrypt_nip17_file(payload).unwrap();

        // Missing `x` tag is accepted with `ciphertext_sha256: None`; AES-GCM still authenticates.
        let tags_without_x = Tags::from_list(vec![
            Tag::custom("file-type", ["image/png"]),
            Tag::custom("encryption-algorithm", ["aes-gcm"]),
            Tag::custom("decryption-key", [enc.decryption_key_hex.clone()]),
            Tag::custom("decryption-nonce", [enc.decryption_nonce_hex.clone()]),
        ]);
        let parsed_no_x = parse_nip17_file_attachment("https://blossom.example/blob", &tags_without_x)
            .expect("missing x tag should be accepted");
        assert_eq!(parsed_no_x.ciphertext_sha256, None);
        assert_eq!(
            decrypt_nip17_file(&enc.ciphertext, &parsed_no_x).expect("decrypts without x"),
            payload
        );
        let mut tampered = enc.ciphertext.clone();
        tampered[0] ^= 0x01;
        assert!(
            decrypt_nip17_file(&tampered, &parsed_no_x).is_err(),
            "AES-GCM authentication must still reject tampered ciphertext when x is None"
        );

        // Present-but-malformed `x` tags (non-hex, short, empty, bare, or conflicting) are rejected.
        for bad_tag in [
            Tag::custom("x", ["not-hex"]),
            Tag::custom("x", ["deadbeef"]),
            Tag::custom("x", [""]),
            Tag::custom("x", Vec::<String>::new()),
        ] {
            let tags_bad_x = Tags::from_list(vec![
                Tag::custom("file-type", ["image/png"]),
                Tag::custom("encryption-algorithm", ["aes-gcm"]),
                Tag::custom("decryption-key", [enc.decryption_key_hex.clone()]),
                Tag::custom("decryption-nonce", [enc.decryption_nonce_hex.clone()]),
                bad_tag,
            ]);
            assert!(
                parse_nip17_file_attachment("https://blossom.example/blob", &tags_bad_x).is_none()
            );
        }

        // Conflicting duplicate `x` tags must also fail closed.
        let tags_conflicting_x = Tags::from_list(vec![
            Tag::custom("file-type", ["image/png"]),
            Tag::custom("encryption-algorithm", ["aes-gcm"]),
            Tag::custom("decryption-key", [enc.decryption_key_hex.clone()]),
            Tag::custom("decryption-nonce", [enc.decryption_nonce_hex.clone()]),
            Tag::custom("x", [enc.ciphertext_sha256_hex.clone()]),
            Tag::custom("x", ["0".repeat(64)]),
        ]);
        assert!(
            parse_nip17_file_attachment("https://blossom.example/blob", &tags_conflicting_x)
                .is_none()
        );
    }

    #[test]
    fn aes256_gcm_key_helpers_round_trip() {
        let key_hex = generate_aes256_key_hex();
        let (nonce_hex, ct) =
            encrypt_aes256_gcm_with_key_hex(&key_hex, b"unwrap-index").expect("encrypts");
        let pt = decrypt_aes256_gcm_with_key_hex(&key_hex, &nonce_hex, &ct).expect("decrypts");
        assert_eq!(pt, b"unwrap-index");
    }

    #[test]
    fn rich_kind15_metadata_tags_round_trip_and_validate() {
        let payload = b"encrypted voice note bytes";
        let enc = encrypt_nip17_file(payload).expect("encrypts");
        let fallbacks = vec![
            "https://mirror1.example/blob".to_string(),
            "http://insecure.example/blob".to_string(),
            "https://127.0.0.1/ssrf".to_string(),
            "https://mirror2.example/blob".to_string(),
            "https://mirror1.example/blob".to_string(), // duplicate
            "javascript:alert(1)".to_string(),
        ];
        let waveform = vec![0u8, 25, 50, 100, 180];
        let tags = Tags::from_list(build_nip17_file_tags_with_options(
            "audio/ogg",
            &enc,
            &Nip17FileTagOptions {
                alt: Some("Voice memo about Friday plans"),
                summary: Some("Friday schedule voice note"),
                fallback: &fallbacks,
                waveform: &waveform,
                filename: Some("../../secret/voice-note.ogg"),
                ..Default::default()
            },
        ));

        let parsed = parse_nip17_file_attachment("https://primary.example/blob", &tags)
            .expect("parses rich kind-15 attachment");
        assert_eq!(parsed.alt.as_deref(), Some("Voice memo about Friday plans"));
        assert_eq!(parsed.summary.as_deref(), Some("Friday schedule voice note"));
        assert_eq!(
            parsed.fallback,
            vec![
                "https://mirror1.example/blob".to_string(),
                "https://mirror2.example/blob".to_string(),
            ]
        );
        assert_eq!(parsed.waveform, vec![0, 25, 50, 100, 100]);
        assert_eq!(parsed.filename.as_deref(), Some("voice-note.ogg"));
    }

    #[test]
    fn parse_kind15_supports_name_tag_fallback_multi_element_waveform_and_filters_primary_fallback() {
        let enc = encrypt_nip17_file(b"audio").unwrap();
        let tags = Tags::from_list(vec![
            Tag::custom("file-type", ["audio/mpeg"]),
            Tag::custom("encryption-algorithm", ["aes-gcm"]),
            Tag::custom("decryption-key", [enc.decryption_key_hex.clone()]),
            Tag::custom("decryption-nonce", [enc.decryption_nonce_hex.clone()]),
            Tag::custom("name", ["C:\\Users\\alice\\Downloads\\clip.mp3"]),
            Tag::custom("waveform", ["-5 12 foo 105", "42"]),
            Tag::custom("fallback", ["https://primary.example/blob"]),
            Tag::custom("fallback", ["https://backup.example/blob"]),
            Tag::custom("fallback", ["https://user:pass@backup.example/blob"]),
            Tag::custom("fallback", ["https://10.0.0.1/blob"]),
        ]);
        let parsed = parse_nip17_file_attachment("https://primary.example/blob", &tags)
            .expect("parses attachment");
        assert_eq!(parsed.filename.as_deref(), Some("clip.mp3"));
        assert_eq!(parsed.waveform, vec![0, 12, 100, 42]);
        assert_eq!(parsed.fallback, vec!["https://backup.example/blob".to_string()]);
    }

    #[test]
    fn sanitize_nip17_filename_strips_traversal_controls_bidi_and_reserved_chars() {
        assert_eq!(
            sanitize_nip17_filename("vacation.jpg").as_deref(),
            Some("vacation.jpg")
        );
        assert_eq!(
            sanitize_nip17_filename("../../etc/passwd").as_deref(),
            Some("passwd")
        );
        assert_eq!(
            sanitize_nip17_filename("C:\\Windows\\System32\\report.pdf").as_deref(),
            Some("report.pdf")
        );
        assert_eq!(
            sanitize_nip17_filename("dir/sub/my file (1).png").as_deref(),
            Some("my file (1).png")
        );
        assert_eq!(
            sanitize_nip17_filename("bad\x00\r\n\tname.txt").as_deref(),
            Some("badname.txt")
        );
        // Unicode RLO bidi spoofing character stripped
        assert_eq!(
            sanitize_nip17_filename("invoice_\u{202E}fdp.exe").as_deref(),
            Some("invoice_fdp.exe")
        );
        // Leading dotfiles and reserved punctuation neutralized
        assert_eq!(
            sanitize_nip17_filename(".bashrc").as_deref(),
            Some("bashrc")
        );
        assert_eq!(
            sanitize_nip17_filename("a:b*c?\"<d>|e.txt").as_deref(),
            Some("a_b_c___d__e.txt")
        );
        // Traversal-only or empty inputs rejected
        assert_eq!(sanitize_nip17_filename(""), None);
        assert_eq!(sanitize_nip17_filename("   "), None);
        assert_eq!(sanitize_nip17_filename("."), None);
        assert_eq!(sanitize_nip17_filename(".."), None);
        assert_eq!(sanitize_nip17_filename("../../../"), None);
        assert_eq!(sanitize_nip17_filename("///\\\\\\"), None);
        assert_eq!(sanitize_nip17_filename("\x00\n\r"), None);
        // Long filename truncated while preserving extension
        let long_name = format!("{}.pdf", "a".repeat(200));
        let clean = sanitize_nip17_filename(&long_name).expect("sanitizes long name");
        assert!(clean.chars().count() <= MAX_NIP17_FILENAME_CHARS);
        assert!(clean.ends_with(".pdf"));
    }
}
