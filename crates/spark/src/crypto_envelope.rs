//! ChaCha20-Poly1305 AEAD envelope (`NBS1`) for encrypting persisted Spark
//! wallet state and session tokens at rest, keyed deterministically from the
//! 64-byte BIP-39 master seed (`BLAKE3("nostrblue-spark-store-v1" || domain_tag || seed)`).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::error::{SparkError, SparkResult};

const ENVELOPE_MAGIC: &[u8; 4] = b"NBS1";
const NONCE_LEN: usize = 12;

fn derive_store_key(master_seed: &[u8; 64], domain_tag: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nostrblue-spark-store-v1");
    hasher.update(domain_tag.as_bytes());
    hasher.update(master_seed);
    Zeroizing::new(*hasher.finalize().as_bytes())
}

/// Seal arbitrary plaintext bytes with ChaCha20-Poly1305 AEAD (`NBS1` header).
pub fn seal_bytes(
    master_seed: &[u8; 64],
    domain_tag: &str,
    plaintext: &[u8],
) -> SparkResult<Vec<u8>> {
    let key = derive_store_key(master_seed, domain_tag);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: domain_tag.as_bytes(),
            },
        )
        .map_err(|_| SparkError::Crypto("Spark AEAD seal failed".into()))?;

    let mut out = Vec::with_capacity(ENVELOPE_MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Authenticate and decrypt an `NBS1` blob produced by [`seal_bytes`].
pub fn open_bytes(
    master_seed: &[u8; 64],
    domain_tag: &str,
    blob: &[u8],
) -> SparkResult<Zeroizing<Vec<u8>>> {
    let header_len = ENVELOPE_MAGIC.len() + NONCE_LEN;
    if blob.len() <= header_len || &blob[..4] != ENVELOPE_MAGIC {
        return Err(SparkError::Storage(
            "invalid or corrupted encrypted Spark wallet envelope".into(),
        ));
    }
    let nonce_bytes = &blob[4..header_len];
    let ciphertext = &blob[header_len..];
    let key = derive_store_key(master_seed, domain_tag);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(nonce_bytes),
            Payload {
                msg: ciphertext,
                aad: domain_tag.as_bytes(),
            },
        )
        .map_err(|_| {
            SparkError::Crypto(
                "Spark wallet decryption failed (wrong key or tampered storage)".into(),
            )
        })?;
    Ok(Zeroizing::new(plaintext))
}

/// Serialize `value` as JSON and seal it inside an `NBS1` AEAD envelope.
pub fn seal_json<T: Serialize>(
    master_seed: &[u8; 64],
    domain_tag: &str,
    value: &T,
) -> SparkResult<Vec<u8>> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(value)
            .map_err(|e| SparkError::Storage(format!("serialize Spark state: {e}")))?,
    );
    seal_bytes(master_seed, domain_tag, plaintext.as_slice())
}

/// Authenticate, decrypt, and deserialize a JSON value sealed with [`seal_json`].
pub fn open_json<T: DeserializeOwned>(
    master_seed: &[u8; 64],
    domain_tag: &str,
    blob: &[u8],
) -> SparkResult<T> {
    let plaintext = open_bytes(master_seed, domain_tag, blob)?;
    serde_json::from_slice(plaintext.as_slice())
        .map_err(|e| SparkError::Storage(format!("corrupt decrypted Spark state: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip_and_tamper_rejected() {
        let seed = [0x33u8; 64];
        let payload = vec!["spark".to_string(), "breez.tips".to_string()];
        let sealed = seal_json(&seed, "spark_state_v1", &payload).unwrap();
        assert_eq!(&sealed[..4], b"NBS1");
        let opened: Vec<String> = open_json(&seed, "spark_state_v1", &sealed).unwrap();
        assert_eq!(opened, payload);

        assert!(open_json::<Vec<String>>(&seed, "wrong_domain", &sealed).is_err());
        assert!(open_json::<Vec<String>>(&[0x77u8; 64], "spark_state_v1", &sealed).is_err());

        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x80;
        assert!(open_json::<Vec<String>>(&seed, "spark_state_v1", &tampered).is_err());
    }
}
