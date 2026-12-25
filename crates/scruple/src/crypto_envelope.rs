//! ChaCha20-Poly1305 AEAD envelope for encrypting persisted Scruple eCash and L1
//! wallet state at rest, keyed deterministically from the 64-byte BIP-39 master seed
//! (`BLAKE3("nostrblue-scruple-store-v1" || domain_tag || master_seed)`).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::error::{ScrupleError, ScrupleResult};

const ENVELOPE_MAGIC: &[u8; 4] = b"NBS1";
const NONCE_LEN: usize = 12;

fn derive_store_key(master_seed: &[u8; 64], domain_tag: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nostrblue-scruple-store-v1");
    hasher.update(domain_tag.as_bytes());
    hasher.update(master_seed);
    Zeroizing::new(*hasher.finalize().as_bytes())
}

/// Serialize `value` as JSON and seal it with ChaCha20-Poly1305 AEAD (using `domain_tag`
/// as both KDF domain separation and authenticated associated data).
pub fn seal_json<T: Serialize>(
    master_seed: &[u8; 64],
    domain_tag: &str,
    value: &T,
) -> ScrupleResult<Vec<u8>> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(value)
            .map_err(|e| ScrupleError::Storage(format!("serialize state: {e}")))?,
    );
    let key = derive_store_key(master_seed, domain_tag);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_slice(),
                aad: domain_tag.as_bytes(),
            },
        )
        .map_err(|_| ScrupleError::Crypto("AEAD seal failed".into()))?;

    let mut out = Vec::with_capacity(ENVELOPE_MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Authenticate, decrypt, and deserialize a blob produced by [`seal_json`].
pub fn open_json<T: DeserializeOwned>(
    master_seed: &[u8; 64],
    domain_tag: &str,
    blob: &[u8],
) -> ScrupleResult<T> {
    let header_len = ENVELOPE_MAGIC.len() + NONCE_LEN;
    if blob.len() <= header_len || &blob[..4] != ENVELOPE_MAGIC {
        return Err(ScrupleError::Storage(
            "invalid or corrupted encrypted Scruple state envelope".into(),
        ));
    }
    let nonce_bytes = &blob[4..header_len];
    let ciphertext = &blob[header_len..];
    let key = derive_store_key(master_seed, domain_tag);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad: domain_tag.as_bytes(),
                },
            )
            .map_err(|_| {
                ScrupleError::Crypto(
                    "Scruple wallet decryption failed (wrong seed or tampered storage)".into(),
                )
            })?,
    );
    serde_json::from_slice(plaintext.as_slice())
        .map_err(|e| ScrupleError::Storage(format!("corrupt decrypted Scruple state: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_open_roundtrip_and_tamper_rejected() {
        let seed = [0x42u8; 64];
        let payload = vec!["hello".to_string(), "scruple".to_string()];
        let sealed = seal_json(&seed, "ecash_v1", &payload).unwrap();
        let opened: Vec<String> = open_json(&seed, "ecash_v1", &sealed).unwrap();
        assert_eq!(opened, payload);

        // Wrong domain tag fails AAD/key check.
        assert!(open_json::<Vec<String>>(&seed, "onchain_v1", &sealed).is_err());

        // Wrong seed fails decryption.
        let wrong_seed = [0x99u8; 64];
        assert!(open_json::<Vec<String>>(&wrong_seed, "ecash_v1", &sealed).is_err());

        // Flipped bit fails Poly1305 authentication.
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(open_json::<Vec<String>>(&seed, "ecash_v1", &tampered).is_err());
    }
}
