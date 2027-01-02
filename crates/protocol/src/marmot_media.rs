//! Marmot `encrypted-media-v2` (and read-only `encrypted-media-v1`) encryption,
//! decryption, and `imeta` attachment tag codecs (MIP-04).
//!
//! Wire contract:
//! - Source secret: `MLS-Exporter("marmot", b"encrypted-media", 32)` for the
//!   group epoch in which the message is encrypted.
//! - Per-file key: `HKDF-SHA256-Expand(PRK = media_secret, info, 32)` (no
//!   HKDF-Extract step), where
//!   `info = version || 0x00 || plaintext_sha256(32B) || 0x00 || canonical_mime || 0x00 || filename || 0x00 || b"key"`.
//! - AEAD: `ChaCha20-Poly1305` with a random 12-byte nonce and
//!   `aad = version || 0x00 || plaintext_sha256(32B) || 0x00 || canonical_mime || 0x00 || filename`.
//! - Inner `kind 9` tag:
//!   `["imeta", "v encrypted-media-v2", "locator blossom-v1 <url>", "ciphertext_sha256 <64-hex>", "plaintext_sha256 <64-hex>", "nonce <24-hex>", "m <mime>", "filename <name>", ("dim <WxH>"), ("thumbhash <b64>")]`
//!   (`blurhash` is intentionally never emitted for `encrypted-media-v2`).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Legacy Marmot encrypted media format label (accepted read-only on receive).
pub const ENCRYPTED_MEDIA_VERSION_V1: &str = "encrypted-media-v1";

/// Current Marmot encrypted media format label emitted by `nostr.blue`.
pub const ENCRYPTED_MEDIA_VERSION_V2: &str = "encrypted-media-v2";

/// Standard Blossom locator kind in Marmot `imeta` tags.
pub const BLOSSOM_LOCATOR_KIND_V1: &str = "blossom-v1";

/// Maximum encrypted media plaintext payload size accepted for upload (25 MiB).
pub const MAX_ENCRYPTED_MEDIA_BYTES: usize = 25 * 1024 * 1024;

/// Maximum encrypted media ciphertext download size (25 MiB plaintext + 16-byte AEAD tag).
pub const MAX_ENCRYPTED_MEDIA_CIPHERTEXT_BYTES: usize = MAX_ENCRYPTED_MEDIA_BYTES + 16;

/// Encrypted Marmot attachment bytes ready for Blossom upload + `imeta` emission.
#[derive(Clone, Debug)]
pub struct MarmotEncryptedMedia {
    pub ciphertext: Vec<u8>,
    pub ciphertext_sha256_hex: String,
    pub plaintext_sha256_hex: String,
    pub nonce_hex: String,
    pub canonical_mime: String,
    pub filename: String,
    pub plaintext_size: u64,
    pub version: String,
}

/// Parsed `imeta` attachment reference from an inner Marmot `kind 9` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotMediaAttachment {
    pub version: String,
    /// Ordered `(kind, value)` locators, e.g. `("blossom-v1", "https://...")`.
    pub locators: Vec<(String, String)>,
    pub ciphertext_sha256: String,
    pub plaintext_sha256: String,
    pub nonce_hex: String,
    pub media_type: String,
    pub filename: String,
    pub dim: Option<String>,
    pub thumbhash: Option<String>,
}

impl MarmotMediaAttachment {
    /// Return all `blossom-v1` locator URLs in tag order.
    pub fn blossom_urls(&self) -> Vec<String> {
        self.locators
            .iter()
            .filter(|(k, _)| k == BLOSSOM_LOCATOR_KIND_V1)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// Build the exact wire `imeta` tag array for an inner `kind 9` message.
    /// Never emits `blurhash`.
    pub fn build_imeta_tag(&self) -> Vec<String> {
        let mut tag = vec!["imeta".to_string(), format!("v {}", self.version)];
        for (kind, value) in &self.locators {
            tag.push(format!("locator {kind} {value}"));
        }
        tag.push(format!("ciphertext_sha256 {}", self.ciphertext_sha256));
        tag.push(format!("plaintext_sha256 {}", self.plaintext_sha256));
        tag.push(format!("nonce {}", self.nonce_hex));
        tag.push(format!("m {}", self.media_type));
        tag.push(format!("filename {}", self.filename));
        if let Some(ref dim) = self.dim
            && !dim.trim().is_empty() {
                tag.push(format!("dim {}", dim.trim()));
            }
        if let Some(ref th) = self.thumbhash
            && !th.trim().is_empty() {
                tag.push(format!("thumbhash {}", th.trim()));
            }
        tag
    }
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Canonicalize a MIME type per Marmot `encrypted-media-v2` rules:
/// strip `;params`, trim HTTP whitespace, lowercase, validate `type/subtype`
/// HTTP token characters (≤64 each, ≤128 total), and map `image/jpg` → `image/jpeg`.
pub fn canonicalize_marmot_mime_v2(value: &str) -> Result<String, String> {
    let media_type = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim_matches(|c| matches!(c, '\u{0009}' | '\u{000a}' | '\u{000c}' | '\u{000d}' | ' '))
        .to_ascii_lowercase();
    let mut parts = media_type.split('/');
    let main_ty = parts.next().unwrap_or_default();
    let sub_ty = parts.next().unwrap_or_default();
    if main_ty.is_empty()
        || sub_ty.is_empty()
        || parts.next().is_some()
        || main_ty.len() > 64
        || sub_ty.len() > 64
        || media_type.len() > 128
        || !main_ty.bytes().all(is_http_token_byte)
        || !sub_ty.bytes().all(is_http_token_byte)
    {
        return Err(format!("invalid canonical MIME type `{value}`"));
    }
    Ok(match media_type.as_str() {
        "image/jpg" => "image/jpeg".to_string(),
        other => other.to_string(),
    })
}

/// Validate a MIP-04 attachment filename: must be non-empty, contain no NUL
/// bytes, and be at most 255 UTF-8 bytes.
pub fn validate_marmot_filename(filename: &str) -> Result<(), String> {
    if filename.is_empty() {
        return Err("Attachment filename cannot be empty".to_string());
    }
    if filename.len() > 255 {
        return Err("Attachment filename exceeds 255 UTF-8 bytes".to_string());
    }
    if filename.as_bytes().contains(&0) {
        return Err("Attachment filename must not contain NUL bytes".to_string());
    }
    Ok(())
}

/// Canonicalize a MIME type per frozen `encrypted-media-v1` rules (for read compat).
pub fn canonicalize_marmot_mime_v1(value: &str) -> Result<String, String> {
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("invalid control byte in MIME type `{value}`"));
    }
    let media_type = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| c.is_ascii_whitespace())
        .to_ascii_lowercase();
    if media_type.is_empty() || !media_type.contains('/') {
        return Err(format!("invalid MIME type `{value}`"));
    }
    Ok(match media_type.as_str() {
        "image/jpg" => "image/jpeg".to_string(),
        other => other.to_string(),
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k0 = Zeroizing::new([0u8; BLOCK_SIZE]);
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        k0[..32].copy_from_slice(&digest);
    } else {
        k0[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Zeroizing::new([0x36u8; BLOCK_SIZE]);
    let mut opad = Zeroizing::new([0x5cu8; BLOCK_SIZE]);
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k0[i];
        opad[i] ^= k0[i];
    }
    let mut inner = Sha256::new();
    inner.update(*ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(*opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

/// RFC 5869 `HKDF-Expand(PRK, info, 32)` using SHA-256 (single output block `T(1)`).
pub fn hkdf_sha256_expand_32(prk: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut msg = Vec::with_capacity(info.len() + 1);
    msg.extend_from_slice(info);
    msg.push(0x01);
    Zeroizing::new(hmac_sha256(prk, &msg))
}

fn media_key_info(
    version: &str,
    plaintext_sha256: &[u8; 32],
    canonical_mime: &str,
    filename: &str,
) -> Vec<u8> {
    let mut info = Vec::with_capacity(
        version.len() + 1 + 32 + 1 + canonical_mime.len() + 1 + filename.len() + 4,
    );
    info.extend_from_slice(version.as_bytes());
    info.push(0);
    info.extend_from_slice(plaintext_sha256);
    info.push(0);
    info.extend_from_slice(canonical_mime.as_bytes());
    info.push(0);
    info.extend_from_slice(filename.as_bytes());
    info.push(0);
    info.extend_from_slice(b"key");
    info
}

/// Build the ChaCha20-Poly1305 AAD for Marmot encrypted media.
pub fn marmot_media_aad(
    version: &str,
    plaintext_sha256: &[u8; 32],
    canonical_mime: &str,
    filename: &str,
) -> Vec<u8> {
    let mut aad =
        Vec::with_capacity(version.len() + 1 + 32 + 1 + canonical_mime.len() + 1 + filename.len());
    aad.extend_from_slice(version.as_bytes());
    aad.push(0);
    aad.extend_from_slice(plaintext_sha256);
    aad.push(0);
    aad.extend_from_slice(canonical_mime.as_bytes());
    aad.push(0);
    aad.extend_from_slice(filename.as_bytes());
    aad
}

/// Derive a 32-byte per-file ChaCha20-Poly1305 key from the group epoch's
/// `MLS-Exporter("marmot", b"encrypted-media", 32)` secret using direct
/// `HKDF-SHA256-Expand(PRK = media_secret, info, 32)`.
pub fn derive_marmot_media_key(
    media_secret: &[u8; 32],
    version: &str,
    plaintext_sha256: &[u8; 32],
    canonical_mime: &str,
    filename: &str,
) -> Zeroizing<[u8; 32]> {
    let info = media_key_info(version, plaintext_sha256, canonical_mime, filename);
    hkdf_sha256_expand_32(media_secret, &info)
}

/// Encrypt plaintext attachment bytes under Marmot `encrypted-media-v2`.
pub fn encrypt_marmot_media_v2(
    media_secret: &[u8; 32],
    plaintext: &[u8],
    mime_type: &str,
    filename: &str,
) -> Result<MarmotEncryptedMedia, String> {
    encrypt_marmot_media_with_version(
        ENCRYPTED_MEDIA_VERSION_V2,
        media_secret,
        plaintext,
        mime_type,
        filename,
    )
}

/// Encrypt plaintext attachment bytes under Marmot `encrypted-media-v1` (for
/// interoperability with groups advertising only the `0x8008` V1 component).
pub fn encrypt_marmot_media_v1(
    media_secret: &[u8; 32],
    plaintext: &[u8],
    mime_type: &str,
    filename: &str,
) -> Result<MarmotEncryptedMedia, String> {
    encrypt_marmot_media_with_version(
        ENCRYPTED_MEDIA_VERSION_V1,
        media_secret,
        plaintext,
        mime_type,
        filename,
    )
}

fn encrypt_marmot_media_with_version(
    version: &str,
    media_secret: &[u8; 32],
    plaintext: &[u8],
    mime_type: &str,
    filename: &str,
) -> Result<MarmotEncryptedMedia, String> {
    if plaintext.is_empty() {
        return Err("Attachment cannot be empty".to_string());
    }
    if plaintext.len() > MAX_ENCRYPTED_MEDIA_BYTES {
        return Err(format!(
            "Attachment exceeds {} MiB limit",
            MAX_ENCRYPTED_MEDIA_BYTES / (1024 * 1024)
        ));
    }
    let clean_name = filename.trim();
    validate_marmot_filename(clean_name)?;
    let canonical_mime = match version {
        ENCRYPTED_MEDIA_VERSION_V2 => canonicalize_marmot_mime_v2(mime_type)?,
        ENCRYPTED_MEDIA_VERSION_V1 => canonicalize_marmot_mime_v1(mime_type)?,
        other => return Err(format!("Unsupported encrypted-media version `{other}`")),
    };

    let plaintext_hash_raw: [u8; 32] = Sha256::digest(plaintext).into();
    let file_key = derive_marmot_media_key(
        media_secret,
        version,
        &plaintext_hash_raw,
        &canonical_mime,
        clean_name,
    );
    let aad = marmot_media_aad(version, &plaintext_hash_raw, &canonical_mime, clean_name);

    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| format!("generate encrypted-media nonce: {e}"))?;

    let cipher = ChaCha20Poly1305::new_from_slice(&*file_key)
        .map_err(|e| format!("init encrypted-media cipher: {e}"))?;
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| "ChaCha20-Poly1305 encryption failed for attachment".to_string())?;

    let ciphertext_sha256_hex = hex::encode(Sha256::digest(&ciphertext));
    let plaintext_sha256_hex = hex::encode(plaintext_hash_raw);

    Ok(MarmotEncryptedMedia {
        ciphertext,
        ciphertext_sha256_hex,
        plaintext_sha256_hex,
        nonce_hex: hex::encode(nonce_bytes),
        canonical_mime,
        filename: clean_name.to_string(),
        plaintext_size: plaintext.len() as u64,
        version: version.to_string(),
    })
}

/// Extract the rightmost standalone 64-hex SHA-256 content hash from a Blossom
/// locator URL's path component (matching MIP-04 V1 Blossom hash binding).
pub fn blossom_content_hash_from_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let path = parsed.path();
    let bytes = path.as_bytes();
    if bytes.len() < 64 {
        return None;
    }
    for end in (64..=bytes.len()).rev() {
        let start = end - 64;
        let slice = &bytes[start..end];
        if !slice.iter().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let prev_is_hex = start > 0 && bytes[start - 1].is_ascii_hexdigit();
        let next_is_hex = end < bytes.len() && bytes[end].is_ascii_hexdigit();
        if !prev_is_hex && !next_is_hex {
            return std::str::from_utf8(slice)
                .ok()
                .map(|s| s.to_ascii_lowercase());
        }
    }
    None
}

/// Verify that a `blossom-v1` locator URL binds its path SHA-256 digest to
/// `expected_ciphertext_sha256` (required by `encrypted-media-v1`).
pub fn v1_blossom_locator_matches_hash(url: &str, expected_ciphertext_sha256: &str) -> bool {
    blossom_content_hash_from_url(url)
        .is_some_and(|h| h.eq_ignore_ascii_case(expected_ciphertext_sha256.trim()))
}

/// Derive the per-file 32-byte ChaCha20-Poly1305 key for an attachment from its
/// epoch's `MLS-Exporter("marmot", b"encrypted-media", 32)` secret (used when
/// exporting `kind 473` history bundles so only per-file keys — NEVER raw epoch
/// exporter secrets — are shared with newly linked devices).
pub fn derive_marmot_media_key_for_attachment(
    media_secret: &[u8; 32],
    attachment: &MarmotMediaAttachment,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let canonical_mime = match attachment.version.as_str() {
        ENCRYPTED_MEDIA_VERSION_V2 => canonicalize_marmot_mime_v2(&attachment.media_type)?,
        ENCRYPTED_MEDIA_VERSION_V1 => canonicalize_marmot_mime_v1(&attachment.media_type)?,
        other => return Err(format!("Unsupported encrypted-media version `{other}`")),
    };
    validate_marmot_filename(&attachment.filename)?;
    let pt_hash_vec = hex::decode(attachment.plaintext_sha256.trim())
        .map_err(|_| "Invalid plaintext_sha256 hex".to_string())?;
    let pt_hash: [u8; 32] = pt_hash_vec
        .try_into()
        .map_err(|_| "plaintext_sha256 must be 32 bytes".to_string())?;
    Ok(derive_marmot_media_key(
        media_secret,
        &attachment.version,
        &pt_hash,
        &canonical_mime,
        &attachment.filename,
    ))
}

/// Decrypt a downloaded Marmot encrypted attachment directly with an imported
/// per-file 32-byte symmetric key (e.g., from a `kind 473` history bundle's
/// `keys` array), enforcing the exact same SHA-256, locator, MIME, filename,
/// and AAD invariants as [`decrypt_marmot_media`].
pub fn decrypt_marmot_media_with_file_key(
    file_key: &[u8; 32],
    ciphertext: &[u8],
    attachment: &MarmotMediaAttachment,
) -> Result<Vec<u8>, String> {
    let (nonce_bytes, aad) = validate_and_prepare_media_decrypt(ciphertext, attachment)?;
    let cipher = ChaCha20Poly1305::new_from_slice(file_key)
        .map_err(|e| format!("init encrypted-media cipher: {e}"))?;
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| "Unable to decrypt MLS attachment with imported per-file key".to_string())?;
    let actual_pt_hash = hex::encode(Sha256::digest(&plaintext));
    if !actual_pt_hash.eq_ignore_ascii_case(&attachment.plaintext_sha256) {
        return Err("Decrypted attachment plaintext SHA-256 mismatch".to_string());
    }
    Ok(plaintext)
}

fn validate_and_prepare_media_decrypt(
    ciphertext: &[u8],
    attachment: &MarmotMediaAttachment,
) -> Result<([u8; 12], Vec<u8>), String> {
    let actual_ct_hash = hex::encode(Sha256::digest(ciphertext));
    if !actual_ct_hash.eq_ignore_ascii_case(&attachment.ciphertext_sha256) {
        return Err("Encrypted attachment ciphertext SHA-256 mismatch".to_string());
    }
    if attachment.version == ENCRYPTED_MEDIA_VERSION_V1 {
        for (loc_kind, loc_val) in &attachment.locators {
            if loc_kind == BLOSSOM_LOCATOR_KIND_V1
                && !v1_blossom_locator_matches_hash(loc_val, &attachment.ciphertext_sha256)
            {
                return Err(
                    "encrypted-media-v1 blossom-v1 locator URL hash does not match ciphertext_sha256"
                        .to_string(),
                );
            }
        }
    }

    let canonical_mime = match attachment.version.as_str() {
        ENCRYPTED_MEDIA_VERSION_V2 => {
            let canon = canonicalize_marmot_mime_v2(&attachment.media_type)?;
            if canon != attachment.media_type {
                return Err(format!(
                    "Non-canonical encrypted-media-v2 MIME type `{}` (expected `{canon}`)",
                    attachment.media_type
                ));
            }
            canon
        }
        ENCRYPTED_MEDIA_VERSION_V1 => canonicalize_marmot_mime_v1(&attachment.media_type)?,
        other => {
            return Err(format!("Unsupported encrypted-media version `{other}`"));
        }
    };
    validate_marmot_filename(&attachment.filename)?;

    let pt_hash_vec = hex::decode(attachment.plaintext_sha256.trim())
        .map_err(|_| "Invalid plaintext_sha256 hex".to_string())?;
    let pt_hash: [u8; 32] = pt_hash_vec
        .try_into()
        .map_err(|_| "plaintext_sha256 must be 32 bytes".to_string())?;

    let nonce_vec = hex::decode(attachment.nonce_hex.trim())
        .map_err(|_| "Invalid encrypted-media nonce hex".to_string())?;
    let nonce_bytes: [u8; 12] = nonce_vec
        .try_into()
        .map_err(|_| "encrypted-media nonce must be 12 bytes".to_string())?;

    let aad = marmot_media_aad(
        &attachment.version,
        &pt_hash,
        &canonical_mime,
        &attachment.filename,
    );
    Ok((nonce_bytes, aad))
}

/// Decrypt a downloaded Marmot encrypted attachment using candidate epoch
/// `encrypted-media` exporter secrets (current epoch + retained past epochs).
///
/// Enforces:
/// 1. Pre-decrypt `SHA-256(ciphertext) == attachment.ciphertext_sha256`
/// 2. Supported version (`encrypted-media-v2` or `encrypted-media-v1`)
/// 3. Authenticated ChaCha20-Poly1305 decryption with canonical AAD
/// 4. Post-decrypt `SHA-256(plaintext) == attachment.plaintext_sha256`
pub fn decrypt_marmot_media(
    candidate_secrets: &[(u64, Zeroizing<[u8; 32]>)],
    ciphertext: &[u8],
    attachment: &MarmotMediaAttachment,
) -> Result<Vec<u8>, String> {
    if candidate_secrets.is_empty() {
        return Err("No MLS media exporter secrets available for this group".to_string());
    }
    let (nonce_bytes, aad) = validate_and_prepare_media_decrypt(ciphertext, attachment)?;
    let canonical_mime = match attachment.version.as_str() {
        ENCRYPTED_MEDIA_VERSION_V2 => canonicalize_marmot_mime_v2(&attachment.media_type)?,
        _ => canonicalize_marmot_mime_v1(&attachment.media_type)?,
    };
    let pt_hash_vec = hex::decode(attachment.plaintext_sha256.trim())
        .map_err(|_| "Invalid plaintext_sha256 hex".to_string())?;
    let pt_hash: [u8; 32] = pt_hash_vec
        .try_into()
        .map_err(|_| "plaintext_sha256 must be 32 bytes".to_string())?;

    for (_epoch, secret) in candidate_secrets {
        let file_key = derive_marmot_media_key(
            secret,
            &attachment.version,
            &pt_hash,
            &canonical_mime,
            &attachment.filename,
        );
        let Ok(cipher) = ChaCha20Poly1305::new_from_slice(&*file_key) else {
            continue;
        };
        if let Ok(plaintext) = cipher.decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        ) {
            let actual_pt_hash = hex::encode(Sha256::digest(&plaintext));
            if !actual_pt_hash.eq_ignore_ascii_case(&attachment.plaintext_sha256) {
                return Err("Decrypted attachment plaintext SHA-256 mismatch".to_string());
            }
            return Ok(plaintext);
        }
    }

    Err("Unable to decrypt MLS attachment with current or retained epoch keys".to_string())
}

fn is_valid_hex_len(s: &str, bytes_len: usize) -> bool {
    s.len() == bytes_len * 2 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_dim(s: &str) -> bool {
    let Some((w, h)) = s.split_once('x') else {
        return false;
    };
    let Ok(wv) = w.parse::<u32>() else {
        return false;
    };
    let Ok(hv) = h.parse::<u32>() else {
        return false;
    };
    wv > 0 && hv > 0 && wv <= 65_535 && hv <= 65_535 && format!("{wv}x{hv}") == s
}

fn is_valid_thumbhash(s: &str) -> bool {
    // ThumbHash base64 representation is bounded to 1..=64 characters with at most
    // two trailing `=` padding bytes (matching MDK MIP-04 validation).
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let trimmed = s.trim_end_matches('=');
    let pad_len = s.len() - trimmed.len();
    !trimmed.is_empty()
        && pad_len <= 2
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
}

/// Verified safe inline rendering classification for a decrypted Marmot attachment.
///
/// Never trusts the sender-declared `imeta` MIME type alone: magic bytes of the
/// decrypted payload must match a safe, non-scriptable media format in the same
/// family. Active web types (`image/svg+xml`, `text/html`, `application/xhtml+xml`,
/// scripts) and mismatched payloads always downgrade to [`Self::DownloadOnly`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifiedMarmotMediaKind {
    Image(&'static str),
    Video(&'static str),
    Audio(&'static str),
    DownloadOnly,
}

impl VerifiedMarmotMediaKind {
    /// Returns the verified safe MIME type for inline rendering, or `None` when
    /// the payload must be offered as a safe download only.
    pub fn inline_mime(self) -> Option<&'static str> {
        match self {
            Self::Image(m) | Self::Video(m) | Self::Audio(m) => Some(m),
            Self::DownloadOnly => None,
        }
    }
}

fn is_invisible_or_bidi_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// Sanitize an untrusted sender-supplied attachment filename for UI display and
/// local file save: keeps only the final path component, strips path separators,
/// `:`, control characters, and Unicode bidi/invisible formatting overrides
/// (e.g. RLO `U+202E`), trims leading/trailing dots/whitespace, and caps length
/// to 128 UTF-8 bytes.
pub fn sanitize_marmot_filename(raw: &str) -> String {
    const MAX_BYTES: usize = 128;
    const FALLBACK: &str = "attachment";

    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_invisible_or_bidi_format(*c) && *c != ':')
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        return FALLBACK.to_string();
    }
    if trimmed.len() <= MAX_BYTES {
        return trimmed.to_string();
    }
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.trim_end_matches('.').is_empty()
        && (1..=16).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        let reserved = ext.len() + 1;
        let mut cut = stem.len().min(MAX_BYTES.saturating_sub(reserved));
        while cut > 0 && !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        let short_stem = stem[..cut].trim_end_matches(|c: char| c == '.' || c.is_whitespace());
        let final_stem = if short_stem.is_empty() {
            FALLBACK
        } else {
            short_stem
        };
        return format!("{final_stem}.{ext}");
    }
    let mut cut = MAX_BYTES.min(trimmed.len());
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    let out = trimmed[..cut].trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if out.is_empty() {
        FALLBACK.to_string()
    } else {
        out.to_string()
    }
}

fn sniff_iso_bmff_brand(bytes: &[u8]) -> Option<&[u8; 4]> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        bytes[8..12].try_into().ok()
    } else {
        None
    }
}

fn is_mp3_frame_sync(bytes: &[u8]) -> bool {
    if bytes.len() < 3 || bytes[0] != 0xFF || (bytes[1] & 0xE0) != 0xE0 {
        return false;
    }
    let version = (bytes[1] >> 3) & 0x03;
    let layer = (bytes[1] >> 1) & 0x03;
    let bitrate_idx = (bytes[2] >> 4) & 0x0F;
    let sample_rate_idx = (bytes[2] >> 2) & 0x03;
    version != 1 && layer != 0 && bitrate_idx != 0x0F && sample_rate_idx != 0x03
}

/// Sniff decrypted attachment bytes and cross-check them against the sender's
/// declared `imeta` MIME type using a strict allowlist of non-scriptable media formats.
///
/// Always returns [`VerifiedMarmotMediaKind::DownloadOnly`] for SVG, HTML, XML,
/// scripts, unrecognized payloads, or any declared-vs-sniffed family mismatch.
pub fn verify_marmot_media_for_inline(
    declared_mime: &str,
    bytes: &[u8],
) -> VerifiedMarmotMediaKind {
    let base_declared = declared_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if base_declared.is_empty()
        || base_declared == "image/svg+xml"
        || base_declared.contains("svg")
        || base_declared.contains("html")
        || base_declared.contains("xml")
        || base_declared.contains("javascript")
    {
        return VerifiedMarmotMediaKind::DownloadOnly;
    }

    if matches!(
        base_declared.as_str(),
        "image/jpeg"
            | "image/jpg"
            | "image/png"
            | "image/gif"
            | "image/webp"
            | "image/avif"
            | "image/bmp"
    ) {
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            return VerifiedMarmotMediaKind::Image("image/jpeg");
        }
        if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            return VerifiedMarmotMediaKind::Image("image/png");
        }
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            return VerifiedMarmotMediaKind::Image("image/gif");
        }
        if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            return VerifiedMarmotMediaKind::Image("image/webp");
        }
        if let Some(brand) = sniff_iso_bmff_brand(bytes)
            && (brand == b"avif" || brand == b"avis")
        {
            return VerifiedMarmotMediaKind::Image("image/avif");
        }
        if bytes.len() >= 14 && bytes.starts_with(b"BM") {
            return VerifiedMarmotMediaKind::Image("image/bmp");
        }
        return VerifiedMarmotMediaKind::DownloadOnly;
    }

    if matches!(
        base_declared.as_str(),
        "video/mp4" | "video/quicktime" | "video/webm" | "video/ogg"
    ) {
        if let Some(brand) = sniff_iso_bmff_brand(bytes) {
            if brand == b"avif" || brand == b"avis" || brand == b"heic" || brand == b"mif1" {
                return VerifiedMarmotMediaKind::DownloadOnly;
            }
            if brand == b"qt  " {
                return VerifiedMarmotMediaKind::Video("video/quicktime");
            }
            return VerifiedMarmotMediaKind::Video("video/mp4");
        }
        if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            return VerifiedMarmotMediaKind::Video("video/webm");
        }
        if bytes.starts_with(b"OggS") {
            return VerifiedMarmotMediaKind::Video("video/ogg");
        }
        return VerifiedMarmotMediaKind::DownloadOnly;
    }

    if matches!(
        base_declared.as_str(),
        "audio/mpeg"
            | "audio/mp3"
            | "audio/mp4"
            | "audio/m4a"
            | "audio/x-m4a"
            | "audio/aac"
            | "audio/ogg"
            | "audio/opus"
            | "audio/wav"
            | "audio/x-wav"
            | "audio/wave"
            | "audio/flac"
            | "audio/webm"
    ) {
        if bytes.starts_with(b"ID3") || is_mp3_frame_sync(bytes) {
            return VerifiedMarmotMediaKind::Audio("audio/mpeg");
        }
        if let Some(brand) = sniff_iso_bmff_brand(bytes)
            && !(brand == b"avif" || brand == b"avis" || brand == b"heic" || brand == b"mif1")
        {
            return VerifiedMarmotMediaKind::Audio("audio/mp4");
        }
        if bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] == 0xF1 || bytes[1] == 0xF9) {
            return VerifiedMarmotMediaKind::Audio("audio/aac");
        }
        if bytes.starts_with(b"OggS") {
            return VerifiedMarmotMediaKind::Audio("audio/ogg");
        }
        if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
            return VerifiedMarmotMediaKind::Audio("audio/wav");
        }
        if bytes.starts_with(b"fLaC") {
            return VerifiedMarmotMediaKind::Audio("audio/flac");
        }
        if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            return VerifiedMarmotMediaKind::Audio("audio/webm");
        }
        return VerifiedMarmotMediaKind::DownloadOnly;
    }

    VerifiedMarmotMediaKind::DownloadOnly
}

/// Risk flag detected when verifying a decrypted attachment against its sender-
/// declared MIME type, filename, and magic bytes (R6 hostile-content defense).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MarmotAttachmentRiskKind {
    /// Decrypted magic bytes disagree with the sender-declared MIME type.
    MimeMagicMismatch,
    /// Attachment is an active document (HTML/SVG/XML/JS) or executable binary/script.
    ActiveOrExecutableContent,
    /// Filename masks an executable/active final extension behind a benign extension (e.g. `invoice.pdf.exe`).
    DoubleExtension,
    /// Raw filename contained hidden bidi overrides, control chars, or path traversal sequences.
    TamperedFilename,
}

impl MarmotAttachmentRiskKind {
    pub const fn warning_text(self) -> &'static str {
        match self {
            Self::MimeMagicMismatch => {
                "File contents do not match the sender's declared file type."
            }
            Self::ActiveOrExecutableContent => {
                "This file is an executable, script, or active web document that could run code if opened."
            }
            Self::DoubleExtension => {
                "The filename uses a disguised double extension that may hide an executable or script."
            }
            Self::TamperedFilename => {
                "The original filename contained hidden direction overrides or path traversal characters and was sanitized."
            }
        }
    }
}

/// Complete R6 verification verdict for a decrypted Marmot attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarmotAttachmentRiskReport {
    pub verified_kind: VerifiedMarmotMediaKind,
    pub sanitized_filename: String,
    pub detected_magic_label: Option<&'static str>,
    pub risks: Vec<MarmotAttachmentRiskKind>,
    /// True whenever the user must explicitly confirm before saving/exporting.
    pub requires_save_confirmation: bool,
}

const ACTIVE_OR_EXEC_EXTS: &[&str] = &[
    "html", "htm", "xhtml", "svg", "svgz", "xml", "js", "mjs", "cjs", "exe", "dll", "msi", "msp",
    "bat", "cmd", "com", "scr", "pif", "ps1", "psm1", "sh", "bash", "zsh", "apk", "aab", "dex",
    "jar", "jnlp", "dmg", "pkg", "app", "appimage", "deb", "rpm", "vbs", "vbe", "wsf", "wsh",
    "hta", "lnk", "reg", "desktop",
];

const BENIGN_DECOY_EXTS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "csv", "png", "jpg", "jpeg", "gif",
    "webp", "mp4", "mp3", "wav", "zip",
];

fn sniff_active_or_known_magic(bytes: &[u8]) -> (Option<&'static str>, bool) {
    if bytes.starts_with(b"\x7fELF") {
        return (Some("ELF executable"), true);
    }
    if bytes.starts_with(b"MZ") && bytes.len() >= 64 {
        return (Some("Windows PE executable"), true);
    }
    if bytes.len() >= 4
        && matches!(
            &bytes[0..4],
            [0xFE, 0xED, 0xFA, 0xCE]
                | [0xFE, 0xED, 0xFA, 0xCF]
                | [0xCE, 0xFA, 0xED, 0xFE]
                | [0xCF, 0xFA, 0xED, 0xFE]
                | [0xCA, 0xFE, 0xBA, 0xBE]
        )
    {
        return (Some("Mach-O / Java binary"), true);
    }
    if bytes.starts_with(b"#!") {
        return (Some("shell script"), true);
    }
    // Check trimmed ASCII prefix for HTML/SVG/XML/script markers.
    let prefix_len = bytes.len().min(512);
    if let Ok(head) = std::str::from_utf8(&bytes[..prefix_len]) {
        let lower = head.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']).to_ascii_lowercase();
        if lower.starts_with("<!doctype html")
            || lower.starts_with("<html")
            || lower.starts_with("<script")
        {
            return (Some("HTML/script document"), true);
        }
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            return (Some("SVG active graphic"), true);
        }
    }
    if bytes.starts_with(b"%PDF-") {
        return (Some("PDF document"), false);
    }
    if bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return (Some("ZIP archive"), false);
    }
    (None, false)
}

/// Analyze decrypted attachment bytes, declared MIME type, and raw filename
/// for hostile-content spoofing, executable payloads, double extensions, and
/// filename tampering (R6).
pub fn analyze_marmot_attachment(
    declared_mime: &str,
    raw_filename: &str,
    bytes: &[u8],
) -> MarmotAttachmentRiskReport {
    let verified_kind = verify_marmot_media_for_inline(declared_mime, bytes);
    let sanitized_filename = sanitize_marmot_filename(raw_filename);
    let base_declared = declared_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let mut risks = Vec::new();
    let (detected_magic_label, magic_is_active) = sniff_active_or_known_magic(bytes);

    // 1. Filename tampering (bidi overrides, control chars, or path traversal).
    if raw_filename.contains('/')
        || raw_filename.contains('\\')
        || raw_filename.contains("..")
        || raw_filename
            .chars()
            .any(|c| c.is_control() || is_invisible_or_bidi_format(c))
    {
        risks.push(MarmotAttachmentRiskKind::TamperedFilename);
    }

    // 2. Active/executable MIME, magic bytes, or extension.
    let declared_is_active = base_declared.contains("svg")
        || base_declared.contains("html")
        || base_declared.contains("javascript")
        || base_declared.contains("ecmascript")
        || base_declared.contains("x-sh")
        || base_declared.contains("x-shellscript")
        || base_declared.contains("x-msdownload")
        || base_declared.contains("x-executable")
        || base_declared.contains("x-dosexec")
        || base_declared.contains("vnd.android.package-archive")
        || base_declared.contains("java-archive")
        || base_declared == "application/xml"
        || base_declared == "text/xml";

    let ext_parts: Vec<String> = sanitized_filename
        .split('.')
        .skip(1)
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let final_ext = ext_parts.last().map(String::as_str);
    let ext_is_active = final_ext.is_some_and(|e| ACTIVE_OR_EXEC_EXTS.contains(&e));
    if magic_is_active || declared_is_active || ext_is_active {
        risks.push(MarmotAttachmentRiskKind::ActiveOrExecutableContent);
    }

    // 3. Disguised double extension (e.g. `report.pdf.exe` or `photo.png.html`).
    if ext_parts.len() >= 2
        && ext_is_active
        && ext_parts[..ext_parts.len() - 1]
            .iter()
            .any(|e| BENIGN_DECOY_EXTS.contains(&e.as_str()))
    {
        risks.push(MarmotAttachmentRiskKind::DoubleExtension);
    }

    // 4. Declared MIME vs sniffed magic bytes mismatch.
    let declared_inline_media = base_declared.starts_with("image/")
        || base_declared.starts_with("video/")
        || base_declared.starts_with("audio/");
    if (declared_inline_media && !declared_is_active && verified_kind == VerifiedMarmotMediaKind::DownloadOnly)
        || (base_declared == "application/pdf" && !bytes.starts_with(b"%PDF-"))
        || (magic_is_active && !declared_is_active)
    {
        risks.push(MarmotAttachmentRiskKind::MimeMagicMismatch);
    }

    risks.sort();
    risks.dedup();
    let requires_save_confirmation = !risks.is_empty();
    MarmotAttachmentRiskReport {
        verified_kind,
        sanitized_filename,
        detected_magic_label,
        risks,
        requires_save_confirmation,
    }
}

/// Parse one `imeta` tag array into a validated [`MarmotMediaAttachment`].
///
/// Enforces MIP-04 strict receive validation:
/// - Rejects duplicate single-valued fields (`v`, `ciphertext_sha256`,
///   `plaintext_sha256`, `nonce`, `m`, `filename`, `dim`, `thumbhash`).
/// - Rejects `blurhash` on `encrypted-media-v2`.
/// - Preserves verbatim `filename` bytes (no `.trim()`), rejecting empty, NUL,
///   or `>255` UTF-8 bytes.
/// - Enforces strict canonical `m` on `encrypted-media-v2` and V1 Blossom URL
///   SHA-256 hash binding on `encrypted-media-v1`.
/// - Treats present-empty or out-of-bounds optional `dim` / `thumbhash` render
///   hints as `None` instead of dropping an otherwise valid attachment.
pub fn parse_imeta_tag(tag: &[String]) -> Option<MarmotMediaAttachment> {
    if tag.first().map(String::as_str) != Some("imeta") {
        return None;
    }
    let mut version: Option<String> = None;
    let mut locators: Vec<(String, String)> = Vec::new();
    let mut ciphertext_sha256: Option<String> = None;
    let mut plaintext_sha256: Option<String> = None;
    let mut nonce_hex: Option<String> = None;
    let mut media_type: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut dim: Option<String> = None;
    let mut saw_dim = false;
    let mut thumbhash: Option<String> = None;
    let mut saw_thumbhash = false;
    let mut saw_blurhash = false;

    for entry in tag.iter().skip(1) {
        let Some((key, raw_value)) = entry.split_once(' ') else {
            // Treat bare optional render-hint keys ("dim", "thumbhash") as present-empty
            // (still rejecting duplicates), while tolerating unknown space-less extensions.
            match entry.as_str() {
                "dim" => {
                    if saw_dim {
                        return None;
                    }
                    saw_dim = true;
                }
                "thumbhash" => {
                    if saw_thumbhash {
                        return None;
                    }
                    saw_thumbhash = true;
                }
                "blurhash" => {
                    saw_blurhash = true;
                }
                _ => {}
            }
            continue;
        };
        match key {
            "v" => {
                if version.is_some() {
                    return None;
                }
                let val = raw_value.trim();
                if val.is_empty() {
                    return None;
                }
                version = Some(val.to_string());
            }
            "locator" => {
                let val = raw_value.trim();
                let (loc_kind, loc_val) = val.split_once(' ')?;
                let lk = loc_kind.trim();
                let lv = loc_val.trim();
                if lk.is_empty() || lv.is_empty() {
                    return None;
                }
                locators.push((lk.to_string(), lv.to_string()));
            }
            "ciphertext_sha256" => {
                if ciphertext_sha256.is_some() {
                    return None;
                }
                let val = raw_value.trim();
                if val.is_empty() {
                    return None;
                }
                ciphertext_sha256 = Some(val.to_ascii_lowercase());
            }
            "plaintext_sha256" => {
                if plaintext_sha256.is_some() {
                    return None;
                }
                let val = raw_value.trim();
                if val.is_empty() {
                    return None;
                }
                plaintext_sha256 = Some(val.to_ascii_lowercase());
            }
            "nonce" => {
                if nonce_hex.is_some() {
                    return None;
                }
                let val = raw_value.trim();
                if val.is_empty() {
                    return None;
                }
                nonce_hex = Some(val.to_ascii_lowercase());
            }
            "m" => {
                if media_type.is_some() {
                    return None;
                }
                if raw_value.is_empty() {
                    return None;
                }
                media_type = Some(raw_value.to_string());
            }
            "filename" => {
                if filename.is_some() {
                    return None;
                }
                // Do NOT trim `filename`: AAD & HKDF bind the exact wire bytes.
                validate_marmot_filename(raw_value).ok()?;
                filename = Some(raw_value.to_string());
            }
            "dim" => {
                if saw_dim {
                    return None;
                }
                saw_dim = true;
                let val = raw_value.trim();
                if is_valid_dim(val) {
                    dim = Some(val.to_string());
                }
            }
            "thumbhash" => {
                if saw_thumbhash {
                    return None;
                }
                saw_thumbhash = true;
                let val = raw_value.trim();
                if is_valid_thumbhash(val) {
                    thumbhash = Some(val.to_string());
                }
            }
            "blurhash" => {
                saw_blurhash = true;
            }
            _ => {}
        }
    }

    let version = version?;
    if version != ENCRYPTED_MEDIA_VERSION_V2 && version != ENCRYPTED_MEDIA_VERSION_V1 {
        return None;
    }
    if version == ENCRYPTED_MEDIA_VERSION_V2 && saw_blurhash {
        return None;
    }
    if locators.is_empty() {
        return None;
    }
    let ciphertext_sha256 = ciphertext_sha256?;
    let plaintext_sha256 = plaintext_sha256?;
    let nonce_hex = nonce_hex?;
    if !is_valid_hex_len(&ciphertext_sha256, 32)
        || !is_valid_hex_len(&plaintext_sha256, 32)
        || !is_valid_hex_len(&nonce_hex, 12)
    {
        return None;
    }
    let media_type = media_type?;
    if version == ENCRYPTED_MEDIA_VERSION_V2 {
        let canon = canonicalize_marmot_mime_v2(&media_type).ok()?;
        if canon != media_type {
            return None;
        }
    } else {
        canonicalize_marmot_mime_v1(&media_type).ok()?;
        // MIP-04 V1 binds every `blossom-v1` locator URL's path SHA-256 to `ciphertext_sha256`.
        for (loc_kind, loc_val) in &locators {
            if loc_kind == BLOSSOM_LOCATOR_KIND_V1
                && !v1_blossom_locator_matches_hash(loc_val, &ciphertext_sha256)
            {
                return None;
            }
        }
    }
    let filename = filename?;

    Some(MarmotMediaAttachment {
        version,
        locators,
        ciphertext_sha256,
        plaintext_sha256,
        nonce_hex,
        media_type,
        filename,
        dim,
        thumbhash,
    })
}

/// Extract all valid Marmot encrypted-media `imeta` attachments from an inner
/// `kind 9` message's tag list.
pub fn parse_imeta_tags(tags: &[Vec<String>]) -> Vec<MarmotMediaAttachment> {
    tags.iter().filter_map(|t| parse_imeta_tag(t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hkdf_sha256_expand_matches_rfc5869_test_case_1() {
        // RFC 5869 Appendix A.1:
        // PRK  = 0x077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5
        // info = 0xf0f1f2f3f4f5f6f7f8f9
        // First 32 bytes of OKM (T(1)):
        //        0x3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf
        let prk =
            hex::decode("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5").unwrap();
        let info = hex::decode("f0f1f2f3f4f5f6f7f8f9").unwrap();
        let expected =
            hex::decode("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf").unwrap();
        let actual = hkdf_sha256_expand_32(&prk, &info);
        assert_eq!(actual.as_slice(), expected.as_slice());
    }

    #[test]
    fn verify_marmot_media_rejects_svg_html_and_magic_byte_spoofing() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"/>";
        let html = b"<!DOCTYPE html><script>alert(1)</script>";

        assert_eq!(
            verify_marmot_media_for_inline("image/png", &png),
            VerifiedMarmotMediaKind::Image("image/png")
        );
        assert_eq!(
            verify_marmot_media_for_inline("image/svg+xml", svg),
            VerifiedMarmotMediaKind::DownloadOnly
        );
        assert_eq!(
            verify_marmot_media_for_inline("image/png", svg),
            VerifiedMarmotMediaKind::DownloadOnly
        );
        assert_eq!(
            verify_marmot_media_for_inline("image/jpeg", html),
            VerifiedMarmotMediaKind::DownloadOnly
        );
        assert_eq!(
            verify_marmot_media_for_inline("text/html", html),
            VerifiedMarmotMediaKind::DownloadOnly
        );
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        assert_eq!(
            verify_marmot_media_for_inline("image/png", &jpeg),
            VerifiedMarmotMediaKind::Image("image/jpeg")
        );
    }

    #[test]
    fn sanitize_marmot_filename_strips_bidi_rlo_paths_and_controls() {
        assert_eq!(
            sanitize_marmot_filename("../../etc/safe\u{202E}gnp.exe"),
            "safegnp.exe"
        );
        assert_eq!(
            sanitize_marmot_filename("C:\\Users\\evil\\..\\..\\.hidden\x00.txt"),
            "hidden.txt"
        );
        assert_eq!(sanitize_marmot_filename("   ...  "), "attachment");
        let long = format!("{}.png", "a".repeat(200));
        let sanitized = sanitize_marmot_filename(&long);
        assert!(sanitized.len() <= 128);
        assert!(sanitized.ends_with(".png"));
    }

    #[test]
    fn encrypted_media_v2_roundtrip_imeta_and_tamper_checks() {
        let epoch_secret_old = [0x11u8; 32];
        let epoch_secret_new = [0x22u8; 32];
        let payload = b"secret photo bytes inside MLS encrypted-media-v2";

        let enc = encrypt_marmot_media_v2(
            &epoch_secret_old,
            payload,
            "IMAGE/JPG; charset=binary",
            "vacation.jpg",
        )
        .expect("encrypts");
        assert_eq!(enc.canonical_mime, "image/jpeg");
        assert_eq!(enc.version, ENCRYPTED_MEDIA_VERSION_V2);

        let att = MarmotMediaAttachment {
            version: enc.version.clone(),
            locators: vec![(
                BLOSSOM_LOCATOR_KIND_V1.to_string(),
                format!("https://blossom.example/{}", enc.ciphertext_sha256_hex),
            )],
            ciphertext_sha256: enc.ciphertext_sha256_hex.clone(),
            plaintext_sha256: enc.plaintext_sha256_hex.clone(),
            nonce_hex: enc.nonce_hex.clone(),
            media_type: enc.canonical_mime.clone(),
            filename: enc.filename.clone(),
            dim: Some("800x600".to_string()),
            thumbhash: Some("1QcSHQRnh493V4dIh4eXh1h4kJUI".to_string()),
        };

        let tag = att.build_imeta_tag();
        assert!(!tag.iter().any(|s| s.starts_with("blurhash ")));
        let parsed = parse_imeta_tags(&[tag]);
        assert_eq!(parsed, vec![att.clone()]);

        // Decrypt succeeds even when current epoch moved on, via retained past epoch secret.
        let candidates = vec![
            (2u64, Zeroizing::new(epoch_secret_new)),
            (1u64, Zeroizing::new(epoch_secret_old)),
        ];
        let decrypted =
            decrypt_marmot_media(&candidates, &enc.ciphertext, &parsed[0]).expect("decrypts");
        assert_eq!(decrypted, payload);

        // Tampering ciphertext triggers pre-decrypt ciphertext_sha256 mismatch.
        let mut tampered_ct = enc.ciphertext.clone();
        tampered_ct[0] ^= 0xff;
        let err = decrypt_marmot_media(&candidates, &tampered_ct, &parsed[0]).unwrap_err();
        assert!(err.contains("ciphertext SHA-256"), "got: {err}");

        // Tampering filename breaks HKDF/AAD binding.
        let mut tampered_att = parsed[0].clone();
        tampered_att.filename = "other.jpg".to_string();
        assert!(decrypt_marmot_media(&candidates, &enc.ciphertext, &tampered_att).is_err());

        // Strict MIP-04 receive rules:
        // - Reject blurhash on encrypted-media-v2
        let mut with_blurhash = att.build_imeta_tag();
        with_blurhash.push("blurhash L6PZfSi_.AyE_3t7t7R**0o#DgR4".to_string());
        assert!(parse_imeta_tag(&with_blurhash).is_none());

        // - Reject duplicate single-valued fields
        let mut with_dup = att.build_imeta_tag();
        with_dup.push(format!("nonce {}", att.nonce_hex));
        assert!(parse_imeta_tag(&with_dup).is_none());

        // - Reject non-canonical MIME on v2
        let mut bad_mime = att.clone();
        bad_mime.media_type = "IMAGE/JPEG".to_string();
        assert!(parse_imeta_tag(&bad_mime.build_imeta_tag()).is_none());

        // - Reject NUL byte or >255 byte filename
        let mut nul_name = att.clone();
        nul_name.filename = "bad\0name.jpg".to_string();
        assert!(parse_imeta_tag(&nul_name.build_imeta_tag()).is_none());
        let mut long_name = att.clone();
        long_name.filename = "a".repeat(256);
        assert!(parse_imeta_tag(&long_name.build_imeta_tag()).is_none());

        // - Preserve untrimmed filename verbatim
        let mut padded_name = att.clone();
        padded_name.filename = " spaced.jpg ".to_string();
        let parsed_padded = parse_imeta_tag(&padded_name.build_imeta_tag()).unwrap();
        assert_eq!(parsed_padded.filename, " spaced.jpg ");

        // - Reject control bytes in v1 MIME
        assert!(canonicalize_marmot_mime_v1("image/png\0").is_err());

        // - Tolerate unknown space-less extension entries without failing parse
        let mut with_flag = att.build_imeta_tag();
        with_flag.push("experimental_flag".to_string());
        assert_eq!(parse_imeta_tag(&with_flag), Some(att));
    }

    #[test]
    fn parse_imeta_ignores_empty_or_out_of_bounds_optional_dim_and_thumbhash() {
        let secret = [0x33u8; 32];
        let enc = encrypt_marmot_media_v2(&secret, b"hello image", "image/png", "pic.png")
            .expect("encrypt v2");
        let base_att = MarmotMediaAttachment {
            version: enc.version.clone(),
            locators: vec![(
                BLOSSOM_LOCATOR_KIND_V1.to_string(),
                format!("https://blossom.example/{}", enc.ciphertext_sha256_hex),
            )],
            ciphertext_sha256: enc.ciphertext_sha256_hex.clone(),
            plaintext_sha256: enc.plaintext_sha256_hex.clone(),
            nonce_hex: enc.nonce_hex.clone(),
            media_type: enc.canonical_mime.clone(),
            filename: enc.filename.clone(),
            dim: None,
            thumbhash: None,
        };

        // Present-empty dim/thumbhash must degrade to `None` instead of dropping the attachment.
        let mut empty_hints = base_att.build_imeta_tag();
        empty_hints.push("dim ".to_string());
        empty_hints.push("thumbhash ".to_string());
        let parsed_empty = parse_imeta_tag(&empty_hints).expect("attachment stays valid");
        assert_eq!(parsed_empty.dim, None);
        assert_eq!(parsed_empty.thumbhash, None);

        // Out-of-bounds dim (0x0 / >65535) and overlong/invalid thumbhash must degrade to `None`.
        let mut bad_hints = base_att.build_imeta_tag();
        bad_hints.push("dim 70000x0".to_string());
        bad_hints.push(format!("thumbhash {}", "A".repeat(65)));
        let parsed_bad = parse_imeta_tag(&bad_hints).expect("attachment stays valid");
        assert_eq!(parsed_bad.dim, None);
        assert_eq!(parsed_bad.thumbhash, None);

        // Duplicate `dim` (even when first was empty) must still be rejected.
        let mut dup_dim = base_att.build_imeta_tag();
        dup_dim.push("dim ".to_string());
        dup_dim.push("dim 100x100".to_string());
        assert!(parse_imeta_tag(&dup_dim).is_none());
    }

    #[test]
    fn encrypted_media_v1_roundtrip_and_blossom_hash_binding() {
        let secret = [0x44u8; 32];
        let payload = b"legacy v1 group attachment payload";
        let enc = encrypt_marmot_media_v1(&secret, payload, "image/png", "legacy.png")
            .expect("encrypt v1");
        assert_eq!(enc.version, ENCRYPTED_MEDIA_VERSION_V1);

        let good_url = format!("https://blossom.example/blobs/{}.bin", enc.ciphertext_sha256_hex);
        assert_eq!(
            blossom_content_hash_from_url(&good_url).as_deref(),
            Some(enc.ciphertext_sha256_hex.as_str())
        );

        let good_att = MarmotMediaAttachment {
            version: ENCRYPTED_MEDIA_VERSION_V1.to_string(),
            locators: vec![(BLOSSOM_LOCATOR_KIND_V1.to_string(), good_url)],
            ciphertext_sha256: enc.ciphertext_sha256_hex.clone(),
            plaintext_sha256: enc.plaintext_sha256_hex.clone(),
            nonce_hex: enc.nonce_hex.clone(),
            media_type: enc.canonical_mime.clone(),
            filename: enc.filename.clone(),
            dim: None,
            thumbhash: None,
        };
        let parsed = parse_imeta_tag(&good_att.build_imeta_tag()).expect("valid v1 imeta");
        let decrypted = decrypt_marmot_media(&[(1, Zeroizing::new(secret))], &enc.ciphertext, &parsed)
            .expect("decrypt v1");
        assert_eq!(decrypted, payload);

        // Mismatched hash in V1 Blossom locator URL must be rejected on both parse and decrypt.
        let mut wrong_hash_att = good_att.clone();
        wrong_hash_att.locators = vec![(
            BLOSSOM_LOCATOR_KIND_V1.to_string(),
            format!("https://blossom.example/{}", "00".repeat(32)),
        )];
        assert!(parse_imeta_tag(&wrong_hash_att.build_imeta_tag()).is_none());
        assert!(
            decrypt_marmot_media(&[(1, Zeroizing::new(secret))], &enc.ciphertext, &wrong_hash_att)
                .is_err()
        );

        // Missing hash in V1 Blossom locator URL must also be rejected.
        let mut missing_hash_att = good_att;
        missing_hash_att.locators = vec![(
            BLOSSOM_LOCATOR_KIND_V1.to_string(),
            "https://blossom.example/arbitrary-file.bin".to_string(),
        )];
        assert!(parse_imeta_tag(&missing_hash_att.build_imeta_tag()).is_none());
        assert!(
            decrypt_marmot_media(&[(1, Zeroizing::new(secret))], &enc.ciphertext, &missing_hash_att)
                .is_err()
        );
    }

    #[test]
    fn direct_per_file_key_derive_and_decrypt_roundtrip_without_epoch_secret() {
        let epoch_secret = [0x42u8; 32];
        let plaintext = b"imported history attachment payload";
        let enc = encrypt_marmot_media_v2(&epoch_secret, plaintext, "image/png", "photo.png")
            .expect("encrypt v2");
        let att = MarmotMediaAttachment {
            version: enc.version.clone(),
            locators: vec![(
                BLOSSOM_LOCATOR_KIND_V1.to_string(),
                format!("https://blossom.example/{}", enc.ciphertext_sha256_hex),
            )],
            ciphertext_sha256: enc.ciphertext_sha256_hex.clone(),
            plaintext_sha256: enc.plaintext_sha256_hex.clone(),
            nonce_hex: enc.nonce_hex.clone(),
            media_type: enc.canonical_mime.clone(),
            filename: enc.filename.clone(),
            dim: None,
            thumbhash: None,
        };

        let file_key = derive_marmot_media_key_for_attachment(&epoch_secret, &att)
            .expect("derive per-file key");
        assert_ne!(file_key.as_slice(), &epoch_secret);

        let decrypted = decrypt_marmot_media_with_file_key(&file_key, &enc.ciphertext, &att)
            .expect("decrypt with direct per-file key");
        assert_eq!(decrypted, plaintext);

        // Wrong per-file key must fail authentication.
        let mut wrong_key = *file_key;
        wrong_key[0] ^= 0xff;
        assert!(decrypt_marmot_media_with_file_key(&wrong_key, &enc.ciphertext, &att).is_err());
    }

    #[test]
    fn analyze_marmot_attachment_flags_spoofing_executables_double_ext_and_bidi() {
        // Genuine PNG passes cleanly with zero save confirmation required.
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
        let clean = analyze_marmot_attachment("image/png", "photo.png", &png);
        assert_eq!(clean.verified_kind, VerifiedMarmotMediaKind::Image("image/png"));
        assert!(!clean.requires_save_confirmation);
        assert!(clean.risks.is_empty());

        // HTML masquerading as image/png flags MIME mismatch + active content.
        let html = b"<!DOCTYPE html><html><script>alert(1)</script></html>";
        let spoofed = analyze_marmot_attachment("image/png", "photo.png", html);
        assert_eq!(spoofed.verified_kind, VerifiedMarmotMediaKind::DownloadOnly);
        assert!(spoofed.requires_save_confirmation);
        assert!(spoofed.risks.contains(&MarmotAttachmentRiskKind::MimeMagicMismatch));
        assert!(spoofed.risks.contains(&MarmotAttachmentRiskKind::ActiveOrExecutableContent));

        // Double extension + Windows PE + bidi RLO flags all 4 risks.
        let mut pe = vec![0u8; 80];
        pe[0] = b'M';
        pe[1] = b'Z';
        let hostile = analyze_marmot_attachment(
            "application/pdf",
            "../invoice\u{202E}.pdf.exe",
            &pe,
        );
        assert!(hostile.requires_save_confirmation);
        assert!(hostile.risks.contains(&MarmotAttachmentRiskKind::MimeMagicMismatch));
        assert!(hostile.risks.contains(&MarmotAttachmentRiskKind::ActiveOrExecutableContent));
        assert!(hostile.risks.contains(&MarmotAttachmentRiskKind::DoubleExtension));
        assert!(hostile.risks.contains(&MarmotAttachmentRiskKind::TamperedFilename));
    }
}
