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
//! - Optional tags: `ox` (plaintext sha256), `size`, `dim`, `blurhash`, `thumb`, `fallback`

use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, AesGcm, Nonce};
use nostr::event::{Tag, Tags};
use rand::RngCore;
use sha2::{Digest, Sha256};

/// NIP-17 encrypted file message rumor kind.
pub const KIND_ENCRYPTED_FILE_MESSAGE: u16 = 15;

/// Parsed metadata for a NIP-17 kind-15 encrypted media rumor.
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// Parse a kind-15 rumor's URL and encryption metadata tags.
///
/// Per NIP-17, requires `file-type`, `encryption-algorithm` (`aes-gcm`),
/// `decryption-key`, `decryption-nonce`, and a valid 64-hex `x` ciphertext hash.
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
    let ciphertext_sha256 = tag_first(tags, "x")
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())?;
    let plaintext_sha256 = tag_first(tags, "ox");
    let size = tag_first(tags, "size").and_then(|s| s.parse::<u64>().ok());
    let dim = tag_first(tags, "dim");
    let blurhash = tag_first(tags, "blurhash");
    let thumbhash = tag_first(tags, "thumbhash");
    Some(Nip17FileAttachment {
        url,
        file_type,
        encryption_algorithm,
        decryption_key,
        decryption_nonce,
        ciphertext_sha256: Some(ciphertext_sha256),
        plaintext_sha256,
        size,
        dim,
        blurhash,
        thumbhash,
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
    let mut tags = vec![
        Tag::custom("file-type", [file_type.to_string()]),
        Tag::custom("encryption-algorithm", ["aes-gcm".to_string()]),
        Tag::custom("decryption-key", [encrypted.decryption_key_hex.clone()]),
        Tag::custom("decryption-nonce", [encrypted.decryption_nonce_hex.clone()]),
        Tag::custom("x", [encrypted.ciphertext_sha256_hex.clone()]),
        Tag::custom("ox", [encrypted.plaintext_sha256_hex.clone()]),
        Tag::custom("size", [encrypted.size.to_string()]),
    ];
    if let Some(d) = dim.filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("dim", [d.to_string()]));
    }
    if let Some(bh) = blurhash.filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("blurhash", [bh.to_string()]));
    }
    if let Some(th) = thumbhash.filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("thumbhash", [th.to_string()]));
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
            ciphertext_sha256: None,
            plaintext_sha256: None,
            size: None,
            dim: None,
            blurhash: None,
            thumbhash: None,
        };
        let pt = decrypt_nip17_file(&ct, &meta).expect("decrypts 16-byte nonce");
        assert_eq!(pt, b"hello 16B");
    }

    #[test]
    fn parse_nip17_file_attachment_requires_valid_x_tag() {
        let enc = encrypt_nip17_file(b"abc").unwrap();
        let tags_without_x = Tags::from_list(vec![
            Tag::custom("file-type", ["image/png"]),
            Tag::custom("encryption-algorithm", ["aes-gcm"]),
            Tag::custom("decryption-key", [enc.decryption_key_hex.clone()]),
            Tag::custom("decryption-nonce", [enc.decryption_nonce_hex.clone()]),
        ]);
        assert!(parse_nip17_file_attachment("https://blossom.example/blob", &tags_without_x).is_none());

        let tags_bad_x = Tags::from_list(vec![
            Tag::custom("file-type", ["image/png"]),
            Tag::custom("encryption-algorithm", ["aes-gcm"]),
            Tag::custom("decryption-key", [enc.decryption_key_hex]),
            Tag::custom("decryption-nonce", [enc.decryption_nonce_hex]),
            Tag::custom("x", ["not-hex"]),
        ]);
        assert!(parse_nip17_file_attachment("https://blossom.example/blob", &tags_bad_x).is_none());
    }
}
