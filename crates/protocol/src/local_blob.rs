//! Authenticated ChaCha20-Poly1305 local blob sealing for device-local
//! storage (keystores, encrypted secrets, and decrypted message logs).
//!
//! Pure AEAD without any OpenMLS dependency so `nostrblue-platform` and
//! `nostrblue-protocol` stay lightweight while `nostrblue-marmot` isolates the
//! MLS stack.

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Nonce,
};

pub const LOCAL_BLOB_PREFIX: &str = "nb-enc-v1:";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MIN_SEALED_BYTES: usize = NONCE_LEN + TAG_LEN;

/// Encrypt an arbitrary UTF-8 local storage blob with ChaCha20-Poly1305 using
/// a 32-byte master key and binding `storage_key` as AAD so blobs cannot be
/// swapped across keys.
pub fn seal_local_blob(
    master_key: &[u8; 32],
    storage_key: &str,
    plaintext: &str,
) -> Result<String, String> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce).map_err(|e| format!("generate local blob nonce: {e}"))?;
    let cipher = ChaCha20Poly1305::new_from_slice(master_key)
        .map_err(|e| format!("init local blob cipher: {e}"))?;
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad: storage_key.as_bytes(),
            },
        )
        .map_err(|_| "local blob encryption failed".to_string())?;
    let mut framed = Vec::with_capacity(NONCE_LEN + ct.len());
    framed.extend_from_slice(&nonce);
    framed.extend_from_slice(&ct);
    Ok(format!(
        "{LOCAL_BLOB_PREFIX}{}",
        BASE64_STANDARD.encode(&framed)
    ))
}

/// Decrypt a local storage blob produced by [`seal_local_blob`].
pub fn open_local_blob(
    master_key: &[u8; 32],
    storage_key: &str,
    encoded: &str,
) -> Result<String, String> {
    let payload = encoded
        .strip_prefix(LOCAL_BLOB_PREFIX)
        .ok_or_else(|| "missing nb-enc-v1 prefix on encrypted blob".to_string())?;
    let decoded = BASE64_STANDARD
        .decode(payload.trim())
        .map_err(|e| format!("decode encrypted blob base64: {e}"))?;
    if decoded.len() < MIN_SEALED_BYTES {
        return Err("encrypted local blob truncated".into());
    }
    let (nonce, ct) = decoded.split_at(NONCE_LEN);
    let cipher = ChaCha20Poly1305::new_from_slice(master_key)
        .map_err(|e| format!("init local blob cipher: {e}"))?;
    let plain = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: storage_key.as_bytes(),
            },
        )
        .map_err(|_| {
            "local blob decryption failed (wrong key, wrong AAD, or tampered)".to_string()
        })?;
    String::from_utf8(plain).map_err(|e| format!("decrypted local blob invalid utf8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_aad_binding() {
        let key = [0x42u8; 32];
        let sealed = seal_local_blob(&key, "slot_a", "hello secret").expect("seal");
        assert!(sealed.starts_with(LOCAL_BLOB_PREFIX));
        let opened = open_local_blob(&key, "slot_a", &sealed).expect("open");
        assert_eq!(opened, "hello secret");
        assert!(open_local_blob(&key, "slot_b", &sealed).is_err());
        let wrong_key = [0x99u8; 32];
        assert!(open_local_blob(&wrong_key, "slot_a", &sealed).is_err());
    }
}
