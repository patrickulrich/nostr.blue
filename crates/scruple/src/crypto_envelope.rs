//! XChaCha20-Poly1305 AEAD envelope (v2, backward-compatible with v1 ChaCha20-Poly1305)
//! for encrypting persisted Scruple eCash and L1 wallet state at rest, keyed deterministically
//! from the 64-byte BIP-39 master seed
//! (`BLAKE3("nostrblue-scruple-store-v1" || domain_tag || master_seed)`).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::ScrupleStorage;

const ENVELOPE_MAGIC_V1: &[u8; 4] = b"NBS1";
const NONCE_LEN_V1: usize = 12;

const ENVELOPE_MAGIC_V2: &[u8; 4] = b"NBS2";
const NONCE_LEN_V2: usize = 24;

fn derive_store_key(master_seed: &[u8; 64], domain_tag: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nostrblue-scruple-store-v1");
    hasher.update(domain_tag.as_bytes());
    hasher.update(master_seed);
    Zeroizing::new(*hasher.finalize().as_bytes())
}

/// Serialize `value` as JSON and seal it with v2 XChaCha20-Poly1305 AEAD (24-byte CSPRNG
/// nonce, using `domain_tag` as both KDF domain separation and authenticated associated data).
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
    let mut nonce_bytes = [0u8; NONCE_LEN_V2];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_slice(),
                aad: domain_tag.as_bytes(),
            },
        )
        .map_err(|_| ScrupleError::Crypto("AEAD seal failed".into()))?;

    let mut out = Vec::with_capacity(ENVELOPE_MAGIC_V2.len() + NONCE_LEN_V2 + ciphertext.len());
    out.extend_from_slice(ENVELOPE_MAGIC_V2);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Authenticate, decrypt, and deserialize a v2 (`NBS2` XChaCha20-Poly1305) or legacy v1
/// (`NBS1` ChaCha20-Poly1305) blob produced by [`seal_json`].
pub fn open_json<T: DeserializeOwned>(
    master_seed: &[u8; 64],
    domain_tag: &str,
    blob: &[u8],
) -> ScrupleResult<T> {
    if blob.len() < 4 {
        return Err(ScrupleError::Storage(
            "invalid or corrupted encrypted Scruple state envelope".into(),
        ));
    }
    let key = derive_store_key(master_seed, domain_tag);
    let plaintext = match &blob[..4] {
        magic if magic == ENVELOPE_MAGIC_V2 => {
            let header_len = ENVELOPE_MAGIC_V2.len() + NONCE_LEN_V2;
            if blob.len() <= header_len {
                return Err(ScrupleError::Storage(
                    "invalid or corrupted encrypted Scruple v2 state envelope".into(),
                ));
            }
            let nonce_bytes = &blob[4..header_len];
            let ciphertext = &blob[header_len..];
            let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
            Zeroizing::new(
                cipher
                    .decrypt(
                        XNonce::from_slice(nonce_bytes),
                        Payload {
                            msg: ciphertext,
                            aad: domain_tag.as_bytes(),
                        },
                    )
                    .map_err(|_| {
                        ScrupleError::Crypto(
                            "Scruple wallet decryption failed (wrong seed or tampered storage)"
                                .into(),
                        )
                    })?,
            )
        }
        magic if magic == ENVELOPE_MAGIC_V1 => {
            let header_len = ENVELOPE_MAGIC_V1.len() + NONCE_LEN_V1;
            if blob.len() <= header_len {
                return Err(ScrupleError::Storage(
                    "invalid or corrupted encrypted Scruple v1 state envelope".into(),
                ));
            }
            let nonce_bytes = &blob[4..header_len];
            let ciphertext = &blob[header_len..];
            let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
            Zeroizing::new(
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
                            "Scruple wallet decryption failed (wrong seed or tampered storage)"
                                .into(),
                        )
                    })?,
            )
        }
        _ => {
            return Err(ScrupleError::Storage(
                "invalid or corrupted encrypted Scruple state envelope".into(),
            ));
        }
    };
    serde_json::from_slice(plaintext.as_slice())
        .map_err(|e| ScrupleError::Storage(format!("corrupt decrypted Scruple state: {e}")))
}

/// Load and AEAD-open encrypted JSON state from `storage`, automatically falling back to
/// `storage.load_backup_blob(key)` on I/O, truncation, or AEAD authentication failure, and
/// repairing the primary blob (without clobbering `.bak`) when the backup decrypts cleanly.
pub async fn load_json_with_backup<T, S>(
    storage: &S,
    key: &str,
    master_seed: &[u8; 64],
    domain_tag: &str,
) -> ScrupleResult<Option<T>>
where
    T: Serialize + DeserializeOwned,
    S: ScrupleStorage,
{
    let primary_err = match storage.load_blob(key).await {
        Ok(Some(blob)) if !blob.is_empty() => match open_json::<T>(master_seed, domain_tag, &blob) {
            Ok(val) => return Ok(Some(val)),
            Err(err) => Some(err),
        },
        Ok(_) => None,
        Err(err) => Some(err),
    };

    if let Ok(Some(bak_blob)) = storage.load_backup_blob(key).await
        && !bak_blob.is_empty()
    {
        match open_json::<T>(master_seed, domain_tag, &bak_blob) {
            Ok(val) => {
                // Best-effort repair of the corrupted/missing primary blob without rotating
                // the corrupt primary over the known-good backup.
                if let Ok(repaired) = seal_json(master_seed, domain_tag, &val) {
                    let _ = storage.repair_primary_blob(key, &repaired).await;
                }
                return Ok(Some(val));
            }
            Err(bak_err) => {
                return Err(primary_err.unwrap_or(bak_err));
            }
        }
    }

    match primary_err {
        Some(err) => Err(err),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal_legacy_v1<T: Serialize>(
        master_seed: &[u8; 64],
        domain_tag: &str,
        value: &T,
    ) -> Vec<u8> {
        let plaintext = serde_json::to_vec(value).unwrap();
        let key = derive_store_key(master_seed, domain_tag);
        let nonce_bytes = [0x11u8; NONCE_LEN_V1];
        let cipher = ChaCha20Poly1305::new(Key::from_slice(key.as_ref()));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext.as_slice(),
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
    fn seal_and_open_roundtrip_and_tamper_rejected() {
        let seed = [0x42u8; 64];
        let payload = vec!["hello".to_string(), "scruple".to_string()];
        let sealed = seal_json(&seed, "ecash_v1", &payload).unwrap();
        assert_eq!(&sealed[..4], ENVELOPE_MAGIC_V2);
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

    #[test]
    fn opens_legacy_nbs1_and_upgrades_to_nbs2_xchacha20() {
        let seed = [0x55u8; 64];
        let payload = vec!["legacy".to_string(), "vault".to_string()];
        let legacy_v1 = seal_legacy_v1(&seed, "ecash_state_v1", &payload);
        assert_eq!(&legacy_v1[..4], ENVELOPE_MAGIC_V1);

        let opened: Vec<String> = open_json(&seed, "ecash_state_v1", &legacy_v1).unwrap();
        assert_eq!(opened, payload);

        let upgraded = seal_json(&seed, "ecash_state_v1", &opened).unwrap();
        assert_eq!(&upgraded[..4], ENVELOPE_MAGIC_V2);
        assert_eq!(
            open_json::<Vec<String>>(&seed, "ecash_state_v1", &upgraded).unwrap(),
            payload
        );
    }
}
