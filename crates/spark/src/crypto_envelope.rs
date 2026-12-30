//! XChaCha20-Poly1305 AEAD envelope (`NBS2`, backward-compatible with legacy `NBS1`
//! ChaCha20-Poly1305) for encrypting persisted Spark wallet state, unilateral exit
//! pedigrees, and session tokens at rest, keyed deterministically from the 64-byte
//! BIP-39 master seed via `blake3::derive_key` (`NBS2`) or legacy BLAKE3 hash (`NBS1`).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::error::{SparkError, SparkResult};

const ENVELOPE_MAGIC_V1: &[u8; 4] = b"NBS1";
const NONCE_LEN_V1: usize = 12;

const ENVELOPE_MAGIC_V2: &[u8; 4] = b"NBS2";
const NONCE_LEN_V2: usize = 24;

fn derive_store_key_v1(master_seed: &[u8; 64], domain_tag: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nostrblue-spark-store-v1");
    hasher.update(domain_tag.as_bytes());
    hasher.update(master_seed);
    Zeroizing::new(*hasher.finalize().as_bytes())
}

fn derive_store_key_v2(master_seed: &[u8; 64], domain_tag: &str) -> Zeroizing<[u8; 32]> {
    let context = format!("nostrblue-spark-store-v2 {domain_tag}");
    Zeroizing::new(blake3::derive_key(&context, master_seed))
}

/// Seal arbitrary plaintext bytes with XChaCha20-Poly1305 AEAD (`NBS2` header,
/// 24-byte random nonce, `blake3::derive_key` domain-separated KDF).
pub fn seal_bytes(
    master_seed: &[u8; 64],
    domain_tag: &str,
    plaintext: &[u8],
) -> SparkResult<Vec<u8>> {
    let key = derive_store_key_v2(master_seed, domain_tag);
    let mut nonce_bytes = [0u8; NONCE_LEN_V2];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: domain_tag.as_bytes(),
            },
        )
        .map_err(|_| SparkError::Crypto("Spark AEAD seal failed".into()))?;

    let mut out = Vec::with_capacity(ENVELOPE_MAGIC_V2.len() + NONCE_LEN_V2 + ciphertext.len());
    out.extend_from_slice(ENVELOPE_MAGIC_V2);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Authenticate and decrypt an `NBS2` (XChaCha20-Poly1305) or legacy `NBS1`
/// (ChaCha20-Poly1305) blob produced by [`seal_bytes`].
pub fn open_bytes(
    master_seed: &[u8; 64],
    domain_tag: &str,
    blob: &[u8],
) -> SparkResult<Zeroizing<Vec<u8>>> {
    if blob.len() < 4 {
        return Err(SparkError::Storage(
            "invalid or corrupted encrypted Spark wallet envelope".into(),
        ));
    }
    match &blob[..4] {
        magic if magic == ENVELOPE_MAGIC_V2 => {
            let header_len = ENVELOPE_MAGIC_V2.len() + NONCE_LEN_V2;
            if blob.len() <= header_len {
                return Err(SparkError::Storage(
                    "invalid or corrupted encrypted Spark v2 wallet envelope".into(),
                ));
            }
            let nonce_bytes = &blob[4..header_len];
            let ciphertext = &blob[header_len..];
            let key = derive_store_key_v2(master_seed, domain_tag);
            let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
            let plaintext = cipher
                .decrypt(
                    XNonce::from_slice(nonce_bytes),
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
        magic if magic == ENVELOPE_MAGIC_V1 => {
            let header_len = ENVELOPE_MAGIC_V1.len() + NONCE_LEN_V1;
            if blob.len() <= header_len {
                return Err(SparkError::Storage(
                    "invalid or corrupted encrypted Spark v1 wallet envelope".into(),
                ));
            }
            let nonce_bytes = &blob[4..header_len];
            let ciphertext = &blob[header_len..];
            let key = derive_store_key_v1(master_seed, domain_tag);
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
        _ => Err(SparkError::Storage(
            "invalid or corrupted encrypted Spark wallet envelope".into(),
        )),
    }
}

/// Serialize `value` as JSON and seal it inside an `NBS2` AEAD envelope.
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

/// Authenticate, decrypt, and deserialize a JSON value sealed with [`seal_json`] (`NBS2` or legacy `NBS1`).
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

    fn seal_bytes_legacy_v1(master_seed: &[u8; 64], domain_tag: &str, plaintext: &[u8]) -> Vec<u8> {
        let key = derive_store_key_v1(master_seed, domain_tag);
        let nonce_bytes = [0x11u8; NONCE_LEN_V1];
        let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: domain_tag.as_bytes(),
                },
            )
            .unwrap();
        let mut out = Vec::with_capacity(ENVELOPE_MAGIC_V1.len() + NONCE_LEN_V1 + ciphertext.len());
        out.extend_from_slice(ENVELOPE_MAGIC_V1);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        out
    }

    #[test]
    fn seal_open_nbs2_roundtrip_and_tamper_rejected() {
        let seed = [0x33u8; 64];
        let payload = vec!["spark".to_string(), "breez.tips".to_string()];
        let sealed = seal_json(&seed, "spark_state_v1", &payload).unwrap();
        assert_eq!(&sealed[..4], b"NBS2");
        let opened: Vec<String> = open_json(&seed, "spark_state_v1", &sealed).unwrap();
        assert_eq!(opened, payload);

        // Distinct nonces on every seal of identical plaintext.
        let sealed_again = seal_json(&seed, "spark_state_v1", &payload).unwrap();
        assert_ne!(&sealed[4..28], &sealed_again[4..28]);

        assert!(open_json::<Vec<String>>(&seed, "wrong_domain", &sealed).is_err());
        assert!(open_json::<Vec<String>>(&[0x77u8; 64], "spark_state_v1", &sealed).is_err());

        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x80;
        assert!(open_json::<Vec<String>>(&seed, "spark_state_v1", &tampered).is_err());
    }

    #[test]
    fn opens_legacy_nbs1_and_upgrades_cleanly_to_nbs2() {
        let seed = [0x55u8; 64];
        let payload = vec!["legacy".to_string(), "spark-vault".to_string()];
        let raw_json = serde_json::to_vec(&payload).unwrap();
        let legacy_blob = seal_bytes_legacy_v1(&seed, "spark_storage_v1", &raw_json);
        assert_eq!(&legacy_blob[..4], b"NBS1");

        // Transparently decrypts legacy NBS1 blob.
        let opened: Vec<String> = open_json(&seed, "spark_storage_v1", &legacy_blob).unwrap();
        assert_eq!(opened, payload);

        // Wrong seed / domain / tampered legacy NBS1 still rejected.
        assert!(open_json::<Vec<String>>(&[0x99u8; 64], "spark_storage_v1", &legacy_blob).is_err());
        assert!(open_json::<Vec<String>>(&seed, "other_domain", &legacy_blob).is_err());
        let mut tampered = legacy_blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(open_json::<Vec<String>>(&seed, "spark_storage_v1", &tampered).is_err());

        // Re-sealing migrates to NBS2 with independent KDF (NBS2 header cannot decode as NBS1).
        let upgraded = seal_json(&seed, "spark_storage_v1", &opened).unwrap();
        assert_eq!(&upgraded[..4], b"NBS2");
        assert_eq!(
            open_json::<Vec<String>>(&seed, "spark_storage_v1", &upgraded).unwrap(),
            payload
        );
    }
}
