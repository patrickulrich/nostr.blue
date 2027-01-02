//! Backup-at-rest cryptography.
//!
//! * **V2 (current — written and read):** the payload is sealed with
//!   XChaCha20-Poly1305 under a 32-byte key derived from the user's passphrase
//!   with scrypt (N = 2^15, r = 8, p = 1) and a random per-backup salt. The
//!   AEAD associated data is bound to the Google account id (`sub`) the backup
//!   belongs to, so a file cannot be replayed under another account nor have
//!   its header rewritten unnoticed.
//! * **Legacy V1 (read-only):** the payload was NIP-44 encrypted under
//!   `HMAC-SHA256("nostrblue-backup-v1", sub)` — a deterministic function of a
//!   public identifier with no secret. That writer is deleted; the reader in
//!   [`legacy_v1`] remains only so existing files can be restored and
//!   re-encrypted as V2.

use base64::Engine;
use chacha20poly1305::{
    aead::{Aead, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};
use nostr::key::{Keys, PublicKey, SecretKey};
use nostr::nips::nip19::ToBech32;
use rand::RngCore;
use zeroize::Zeroizing;

use super::types::ZeroizeString;
use super::types::{
    BackupBundle, BackupBundleV2, BackupBundleV3, BackupEnvelope, KdfParams, LegacyRestorePreview,
    BACKUP_FORMAT_VERSION, BACKUP_FORMAT_VERSION_V3,
};
use nostr::nips::nip49::KeySecurity;
use nostrblue_protocol::nips::nip49;

/// Shortest passphrase accepted. Mirrors the NIP-49 password policy
/// (`nostrblue_protocol::nips::nip49::validate_password`) so one rule covers both.
pub const MIN_PASSPHRASE_LEN: usize = 8;

/// Error text for a missing passphrase — surfaced verbatim by the UI.
pub const PASSPHRASE_REQUIRED: &str = "A backup passphrase is required";

/// Error text returned whenever a default passphrase restore encounters an
/// unauthenticated LegacyV1 file instead of silently downgrading.
pub const LEGACY_V1_MIGRATION_REQUIRED: &str =
    "This backup uses an unencrypted legacy format (V1) without passphrase protection. Explicit legacy migration confirmation is required.";

/// Poly1305 authentication tag length (16 bytes).
const AEAD_TAG_LEN: usize = 16;

/// Upper bound on base64-encoded backup file size accepted before decoding.
const MAX_BACKUP_PAYLOAD_B64_LEN: usize = 2 * 1024 * 1024;

/// Upper bound on ciphertext bytes accepted before running scrypt / AEAD.
const MAX_BACKUP_CIPHERTEXT_LEN: usize = 1024 * 1024;

/// Derives the canonical bech32 `npub1...` for a 64-char hex secret key.
pub fn derive_npub_for_nsec_hex(nsec_hex: &str) -> Result<String, String> {
    let secret_key = SecretKey::from_hex(nsec_hex)
        .map_err(|e| format!("Invalid secret key: {e}"))?;
    let Ok(npub) = Keys::new(secret_key).public_key().to_bech32();
    Ok(npub)
}

/// Verifies that `bundle.nsec_hex` is a valid secret key, matches `bundle.npub`
/// (if present), and matches `expected_npub` (if provided). Returns the derived
/// canonical `npub1...`.
pub fn verify_bundle_npub(
    bundle: &BackupBundle,
    expected_npub: Option<&str>,
) -> Result<String, String> {
    let derived_npub = derive_npub_for_nsec_hex(&bundle.nsec_hex)?;
    if let Some(ref claimed) = bundle.npub
        && claimed != &derived_npub
    {
        return Err("Backup payload secret key does not match its declared npub".to_string());
    }
    if let Some(expected) = expected_npub {
        if !expected.starts_with("npub1") || PublicKey::parse(expected).is_err() {
            return Err("Invalid expected npub for backup restore".to_string());
        }
        if derived_npub != expected {
            return Err("This backup key does not match the selected Nostr account".to_string());
        }
    }
    Ok(derived_npub)
}

/// A passphrase is the only secret protecting a backup, so it may be neither
/// blank nor trivially short. It is used verbatim (never trimmed).
pub fn validate_passphrase(passphrase: &str) -> Result<(), String> {
    if passphrase.trim().is_empty() {
        return Err(PASSPHRASE_REQUIRED.to_string());
    }
    let chars = passphrase.chars().count();
    if chars < MIN_PASSPHRASE_LEN {
        return Err(format!(
            "Backup passphrase must be at least {MIN_PASSPHRASE_LEN} characters"
        ));
    }
    Ok(())
}

/// Derives the 32-byte backup key from the passphrase at the default cost
/// (N = 2^15, r = 8, p = 1). The key is zeroized on drop.
pub fn derive_backup_key(passphrase: &str, salt: &[u8; 16]) -> Result<Zeroizing<[u8; 32]>, String> {
    derive_backup_key_with_params(passphrase, salt, &KdfParams::DEFAULT)
}

/// Derives the key with the cost parameters recorded in a file. They are
/// validated first so a tampered file cannot request an unbounded scratch.
pub fn derive_backup_key_with_params(
    passphrase: &str,
    salt: &[u8; 16],
    kdf: &KdfParams,
) -> Result<Zeroizing<[u8; 32]>, String> {
    kdf.validate()?;
    let params = scrypt::Params::new(kdf.log_n, kdf.r, kdf.p)
        .map_err(|_| "Invalid backup KDF parameters".to_string())?;
    let mut key = Zeroizing::new([0u8; 32]);
    scrypt::scrypt(passphrase.as_bytes(), salt, &params, &mut key[..])
        .map_err(|_| "Backup key derivation failed".to_string())?;
    Ok(key)
}

/// Domain-separation label for the V2 associated data.
const V2_AD_LABEL: &[u8] = b"nostrblue-backup-v2";

/// Domain-separation label for the V3 associated data (adds `npub` binding).
const V3_AD_LABEL: &[u8] = b"nostrblue-backup-v3";

/// Associated data for a V2 seal: every non-secret header field, so tampering
/// with any of them — not least `sub` — breaks authentication.
fn v2_associated_data(sub: &str, kdf: &KdfParams, salt: &[u8; 16], nonce: &[u8; 24]) -> Vec<u8> {
    let mut ad = Vec::with_capacity(V2_AD_LABEL.len() + 11 + sub.len() + salt.len() + nonce.len());
    ad.extend_from_slice(V2_AD_LABEL);
    ad.push(BACKUP_FORMAT_VERSION);
    ad.extend_from_slice(&(sub.len() as u32).to_le_bytes());
    ad.extend_from_slice(sub.as_bytes());
    ad.push(kdf.log_n);
    ad.extend_from_slice(&kdf.r.to_le_bytes());
    ad.extend_from_slice(&kdf.p.to_le_bytes());
    ad.extend_from_slice(salt);
    ad.extend_from_slice(nonce);
    ad
}

/// Associated data for a V3 seal: binds `sub`, `npub`, and every KDF/nonce
/// header field so a Drive attacker cannot swap backup files across Nostr
/// accounts under the same Google account.
fn v3_associated_data(
    sub: &str,
    npub: &str,
    kdf: &KdfParams,
    salt: &[u8; 16],
    nonce: &[u8; 24],
) -> Vec<u8> {
    let mut ad = Vec::with_capacity(
        V3_AD_LABEL.len() + 15 + sub.len() + npub.len() + salt.len() + nonce.len(),
    );
    ad.extend_from_slice(V3_AD_LABEL);
    ad.push(BACKUP_FORMAT_VERSION_V3);
    ad.extend_from_slice(&(sub.len() as u32).to_le_bytes());
    ad.extend_from_slice(sub.as_bytes());
    ad.extend_from_slice(&(npub.len() as u32).to_le_bytes());
    ad.extend_from_slice(npub.as_bytes());
    ad.push(kdf.log_n);
    ad.extend_from_slice(&kdf.r.to_le_bytes());
    ad.extend_from_slice(&kdf.p.to_le_bytes());
    ad.extend_from_slice(salt);
    ad.extend_from_slice(nonce);
    ad
}

/// Validates cheap V2 envelope header invariants BEFORE running CPU-heavy scrypt.
fn validate_v2_header(envelope: &BackupBundleV2, expected_sub: &str) -> Result<(), String> {
    if envelope.v != BACKUP_FORMAT_VERSION {
        return Err(format!("Unsupported backup version {}", envelope.v));
    }
    if envelope.sub != expected_sub {
        return Err("This backup belongs to a different Google account".to_string());
    }
    if envelope.ciphertext.len() < AEAD_TAG_LEN {
        return Err("Backup payload is truncated or corrupted".to_string());
    }
    if envelope.ciphertext.len() > MAX_BACKUP_CIPHERTEXT_LEN {
        return Err("Backup payload exceeds maximum supported size".to_string());
    }
    envelope.kdf.validate()?;
    Ok(())
}

/// Validates cheap V3 envelope header invariants BEFORE running CPU-heavy scrypt.
fn validate_v3_header(
    envelope: &BackupBundleV3,
    expected_sub: &str,
    expected_npub: Option<&str>,
) -> Result<(), String> {
    if envelope.v != BACKUP_FORMAT_VERSION_V3 {
        return Err(format!("Unsupported backup version {}", envelope.v));
    }
    if envelope.sub != expected_sub {
        return Err("This backup belongs to a different Google account".to_string());
    }
    if !envelope.npub.starts_with("npub1") || PublicKey::parse(&envelope.npub).is_err() {
        return Err("Backup envelope has an invalid npub".to_string());
    }
    if let Some(expected) = expected_npub
        && envelope.npub != expected
    {
        return Err("This backup belongs to a different Nostr account".to_string());
    }
    if envelope.ciphertext.len() < AEAD_TAG_LEN {
        return Err("Backup payload is truncated or corrupted".to_string());
    }
    if envelope.ciphertext.len() > MAX_BACKUP_CIPHERTEXT_LEN {
        return Err("Backup payload exceeds maximum supported size".to_string());
    }
    envelope.kdf.validate()?;
    Ok(())
}

/// Low-level seal: encrypts `bundle` under `key` (already derived from the
/// passphrase and `salt` with `kdf`), binding the ciphertext to `sub`.
pub fn encrypt_bundle_v2(
    bundle: &BackupBundle,
    key: &[u8; 32],
    sub: &str,
    salt: &[u8; 16],
    kdf: KdfParams,
) -> Result<BackupBundleV2, String> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(bundle).map_err(|e| format!("Failed to encode backup: {e}"))?,
    );
    let mut nonce = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| "Invalid backup key length".to_string())?;
    let associated_data = v2_associated_data(sub, &kdf, salt, &nonce);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plaintext[..],
                aad: &associated_data,
            },
        )
        .map_err(|_| "Backup encryption failed".to_string())?;
    Ok(BackupBundleV2 {
        v: BACKUP_FORMAT_VERSION,
        sub: sub.to_string(),
        kdf,
        salt: *salt,
        nonce,
        ciphertext,
    })
}

/// Low-level open: decrypts under `key`, which must have been derived from the
/// envelope's own `salt`/`kdf`. `expected_sub` is the account the caller is
/// signed in as; it is part of the associated data, so a ciphertext sealed for
/// one account never opens under another — even if the file's `sub` is edited.
pub fn decrypt_bundle_v2(
    envelope: &BackupBundleV2,
    key: &[u8; 32],
    expected_sub: &str,
) -> Result<BackupBundle, String> {
    validate_v2_header(envelope, expected_sub)?;
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| "Invalid backup key length".to_string())?;
    let associated_data =
        v2_associated_data(expected_sub, &envelope.kdf, &envelope.salt, &envelope.nonce);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&envelope.nonce),
                Payload {
                    msg: envelope.ciphertext.as_slice(),
                    aad: &associated_data,
                },
            )
            .map_err(|_| "Wrong passphrase or corrupted backup".to_string())?,
    );
    serde_json::from_slice(&plaintext[..]).map_err(|_| "Backup payload is malformed".to_string())
}

/// Low-level seal (V3): encrypts `bundle` under `key`, binding the AEAD
/// associated data to both `sub` and `npub`.
pub fn encrypt_bundle_v3(
    bundle: &BackupBundle,
    key: &[u8; 32],
    sub: &str,
    npub: &str,
    salt: &[u8; 16],
    kdf: KdfParams,
) -> Result<BackupBundleV3, String> {
    verify_bundle_npub(bundle, Some(npub))?;
    kdf.validate()?;
    let plaintext = Zeroizing::new(
        serde_json::to_vec(bundle).map_err(|e| format!("Failed to encode backup: {e}"))?,
    );
    let mut nonce = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| "Invalid backup key length".to_string())?;
    let associated_data = v3_associated_data(sub, npub, &kdf, salt, &nonce);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plaintext[..],
                aad: &associated_data,
            },
        )
        .map_err(|_| "Backup encryption failed".to_string())?;
    Ok(BackupBundleV3 {
        v: BACKUP_FORMAT_VERSION_V3,
        sub: sub.to_string(),
        npub: npub.to_string(),
        kdf,
        salt: *salt,
        nonce,
        ciphertext,
    })
}

/// Low-level open (V3): validates header fields, verifies AEAD over `(sub, npub)`,
/// and verifies that the decrypted secret key derives to `npub`.
pub fn decrypt_bundle_v3(
    envelope: &BackupBundleV3,
    key: &[u8; 32],
    expected_sub: &str,
    expected_npub: Option<&str>,
) -> Result<BackupBundle, String> {
    validate_v3_header(envelope, expected_sub, expected_npub)?;
    let bound_npub = expected_npub.unwrap_or(&envelope.npub);
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| "Invalid backup key length".to_string())?;
    let associated_data = v3_associated_data(
        expected_sub,
        bound_npub,
        &envelope.kdf,
        &envelope.salt,
        &envelope.nonce,
    );
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&envelope.nonce),
                Payload {
                    msg: envelope.ciphertext.as_slice(),
                    aad: &associated_data,
                },
            )
            .map_err(|_| "Wrong passphrase or corrupted backup".to_string())?,
    );
    let bundle: BackupBundle = serde_json::from_slice(&plaintext[..])
        .map_err(|_| "Backup payload is malformed".to_string())?;
    verify_bundle_npub(&bundle, Some(bound_npub))?;
    Ok(bundle)
}

/// Seals `bundle` for account `sub` under `passphrase` with a fresh random
/// salt. Refuses a blank or too-short passphrase.
pub fn seal_bundle_v2(
    bundle: &BackupBundle,
    passphrase: &str,
    sub: &str,
) -> Result<BackupBundleV2, String> {
    validate_passphrase(passphrase)?;
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let key = derive_backup_key(passphrase, &salt)?;
    encrypt_bundle_v2(bundle, &key, sub, &salt, KdfParams::DEFAULT)
}

/// Seals `bundle` as a V3 envelope bound to `(sub, npub)` under `passphrase`.
pub fn seal_bundle_v3(
    bundle: &BackupBundle,
    passphrase: &str,
    sub: &str,
    npub: &str,
) -> Result<BackupBundleV3, String> {
    validate_passphrase(passphrase)?;
    verify_bundle_npub(bundle, Some(npub))?;
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let key = derive_backup_key(passphrase, &salt)?;
    encrypt_bundle_v3(bundle, &key, sub, npub, &salt, KdfParams::DEFAULT)
}

/// Opens a V2 envelope with `passphrase`. Validates passphrase and ALL cheap
/// envelope header invariants (`v`, `sub`, ciphertext length, KDF cost/work
/// ceiling) BEFORE running scrypt.
pub fn open_bundle_v2(
    envelope: &BackupBundleV2,
    passphrase: &str,
    expected_sub: &str,
) -> Result<BackupBundle, String> {
    validate_passphrase(passphrase)?;
    validate_v2_header(envelope, expected_sub)?;
    let key = derive_backup_key_with_params(passphrase, &envelope.salt, &envelope.kdf)?;
    decrypt_bundle_v2(envelope, &key, expected_sub)
}

/// Opens a V3 envelope with `passphrase`. Validates passphrase and ALL cheap
/// envelope header invariants (`v`, `sub`, `npub`, ciphertext length, KDF
/// cost/work ceiling) BEFORE running scrypt.
pub fn open_bundle_v3(
    envelope: &BackupBundleV3,
    passphrase: &str,
    expected_sub: &str,
    expected_npub: Option<&str>,
) -> Result<BackupBundle, String> {
    validate_passphrase(passphrase)?;
    validate_v3_header(envelope, expected_sub, expected_npub)?;
    let key = derive_backup_key_with_params(passphrase, &envelope.salt, &envelope.kdf)?;
    decrypt_bundle_v3(envelope, &key, expected_sub, expected_npub)
}

/// Serializes a V2 envelope to the text stored in Drive: base64(JSON).
pub fn encode_envelope_v2(envelope: &BackupBundleV2) -> Result<String, String> {
    let json = serde_json::to_vec(envelope)
        .map_err(|e| format!("Failed to encode backup envelope: {e}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(json))
}

/// Serializes a V3 envelope to the text stored in Drive: base64(JSON).
pub fn encode_envelope_v3(envelope: &BackupBundleV3) -> Result<String, String> {
    let json = serde_json::to_vec(envelope)
        .map_err(|e| format!("Failed to encode backup envelope: {e}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(json))
}

/// Parses a downloaded file. A V2/V3 file is base64(JSON) whose decoded bytes
/// start with `{`; anything else is a legacy V1 blob (bare NIP-44 ciphertext).
pub fn parse_envelope(payload: &str) -> Result<BackupEnvelope, String> {
    let trimmed = payload.trim();
    if trimmed.len() > MAX_BACKUP_PAYLOAD_B64_LEN {
        return Err("Backup file exceeds maximum supported size".to_string());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| format!("Backup file is not valid base64: {e}"))?;
    if bytes.first() == Some(&b'{')
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        let declared = value.get("v").and_then(serde_json::Value::as_u64);
        return match declared {
            Some(v) if v == u64::from(BACKUP_FORMAT_VERSION) => {
                serde_json::from_value::<BackupBundleV2>(value)
                    .map(BackupEnvelope::V2)
                    .map_err(|e| format!("Backup file is malformed: {e}"))
            }
            Some(v) if v == u64::from(BACKUP_FORMAT_VERSION_V3) => {
                serde_json::from_value::<BackupBundleV3>(value)
                    .map(BackupEnvelope::V3)
                    .map_err(|e| format!("Backup file is malformed: {e}"))
            }
            Some(v) => Err(format!(
                "Unsupported backup version {v} — this file was written by a newer app version"
            )),
            None => Err("Backup file is missing its version field".to_string()),
        };
    }
    Ok(BackupEnvelope::LegacyV1 { ciphertext: bytes })
}

/// Opens an authenticated (V2 or V3) envelope with `passphrase`, optionally
/// binding the decrypted key to `expected_npub`.
///
/// **P0-26:** Refuses [`BackupEnvelope::LegacyV1`] unconditionally so a
/// passphrase restore can never silently downgrade to unauthenticated V1.
/// Use [`open_legacy_v1_envelope`] only after explicit legacy-migration opt-in.
pub fn open_envelope_for_npub(
    envelope: &BackupEnvelope,
    passphrase: &str,
    expected_sub: &str,
    expected_npub: Option<&str>,
) -> Result<BackupBundle, String> {
    match envelope {
        BackupEnvelope::V3(v3) => open_bundle_v3(v3, passphrase, expected_sub, expected_npub),
        BackupEnvelope::V2(v2) => {
            let bundle = open_bundle_v2(v2, passphrase, expected_sub)?;
            verify_bundle_npub(&bundle, expected_npub)?;
            Ok(bundle)
        }
        BackupEnvelope::LegacyV1 { .. } => Err(LEGACY_V1_MIGRATION_REQUIRED.to_string()),
    }
}

/// Opens an authenticated (V2 or V3) envelope with `passphrase`.
/// Refuses [`BackupEnvelope::LegacyV1`] unconditionally.
pub fn open_envelope(
    envelope: &BackupEnvelope,
    passphrase: &str,
    expected_sub: &str,
) -> Result<BackupBundle, String> {
    open_envelope_for_npub(envelope, passphrase, expected_sub, None)
}

/// Explicitly decrypts an unauthenticated [`BackupEnvelope::LegacyV1`] blob
/// for legacy migration ONLY.
///
/// Verifies that `bundle.nsec_hex` derives to `expected_npub` (when supplied)
/// and matches `bundle.npub` (when present), AND unconditionally strips
/// `bundle.nwc_uri` to `None` while reporting `had_nwc_uri` so an attacker
/// cannot inject a wallet URI via a forged V1 file.
pub fn open_legacy_v1_envelope(
    envelope: &BackupEnvelope,
    expected_sub: &str,
    expected_npub: Option<&str>,
) -> Result<LegacyRestorePreview, String> {
    let BackupEnvelope::LegacyV1 { ciphertext } = envelope else {
        return Err("Backup is not a legacy V1 file".to_string());
    };
    if ciphertext.len() > MAX_BACKUP_CIPHERTEXT_LEN {
        return Err("Backup payload exceeds maximum supported size".to_string());
    }
    let mut bundle = legacy_v1::decrypt(ciphertext, &legacy_v1::derive_key(expected_sub))?;
    let derived_npub = verify_bundle_npub(&bundle, expected_npub)?;
    let had_nwc_uri = bundle
        .nwc_uri
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    bundle.nwc_uri = None;
    Ok(LegacyRestorePreview {
        bundle,
        derived_npub,
        had_nwc_uri,
    })
}

/// Async wrapper around [`seal_bundle_v2`] that offloads CPU-heavy `scrypt`
/// key derivation to `tokio::task::spawn_blocking` on native targets so the
/// UI executor thread never stalls (`D8`).
pub async fn seal_bundle_v2_async(
    bundle: BackupBundle,
    passphrase: ZeroizeString,
    sub: String,
) -> Result<BackupBundleV2, String> {
    validate_passphrase(&passphrase)?;
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::task::spawn_blocking(move || seal_bundle_v2(&bundle, &passphrase, &sub))
            .await
            .map_err(|e| format!("Backup encryption worker failed: {e}"))?
    }
    #[cfg(target_family = "wasm")]
    {
        seal_bundle_v2(&bundle, &passphrase, &sub)
    }
}

/// Async wrapper around [`seal_bundle_v3`] that offloads CPU-heavy `scrypt`
/// key derivation to `tokio::task::spawn_blocking` on native targets.
pub async fn seal_bundle_v3_async(
    bundle: BackupBundle,
    passphrase: ZeroizeString,
    sub: String,
    npub: String,
) -> Result<BackupBundleV3, String> {
    validate_passphrase(&passphrase)?;
    verify_bundle_npub(&bundle, Some(&npub))?;
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::task::spawn_blocking(move || seal_bundle_v3(&bundle, &passphrase, &sub, &npub))
            .await
            .map_err(|e| format!("Backup encryption worker failed: {e}"))?
    }
    #[cfg(target_family = "wasm")]
    {
        seal_bundle_v3(&bundle, &passphrase, &sub, &npub)
    }
}

/// Async wrapper around [`open_envelope_for_npub`] that offloads CPU-heavy
/// `scrypt` key derivation to `tokio::task::spawn_blocking` on native targets.
pub async fn open_envelope_for_npub_async(
    envelope: BackupEnvelope,
    passphrase: ZeroizeString,
    expected_sub: String,
    expected_npub: Option<String>,
) -> Result<BackupBundle, String> {
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::task::spawn_blocking(move || {
            open_envelope_for_npub(&envelope, &passphrase, &expected_sub, expected_npub.as_deref())
        })
        .await
        .map_err(|e| format!("Backup decryption worker failed: {e}"))?
    }
    #[cfg(target_family = "wasm")]
    {
        open_envelope_for_npub(&envelope, &passphrase, &expected_sub, expected_npub.as_deref())
    }
}

/// Async wrapper around [`open_envelope`] that offloads CPU-heavy `scrypt`
/// key derivation to `tokio::task::spawn_blocking` on native targets (`D8`).
pub async fn open_envelope_async(
    envelope: BackupEnvelope,
    passphrase: ZeroizeString,
    expected_sub: String,
) -> Result<BackupBundle, String> {
    open_envelope_for_npub_async(envelope, passphrase, expected_sub, None).await
}

/// Async wrapper around [`open_legacy_v1_envelope`].
pub async fn open_legacy_v1_envelope_async(
    envelope: BackupEnvelope,
    expected_sub: String,
    expected_npub: Option<String>,
) -> Result<LegacyRestorePreview, String> {
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::task::spawn_blocking(move || {
            open_legacy_v1_envelope(&envelope, &expected_sub, expected_npub.as_deref())
        })
        .await
        .map_err(|e| format!("Legacy backup decryption worker failed: {e}"))?
    }
    #[cfg(target_family = "wasm")]
    {
        open_legacy_v1_envelope(&envelope, &expected_sub, expected_npub.as_deref())
    }
}

/// Reader for the pre-passphrase (V1) format. **Read-only by construction:**
/// there is no writer here, and none may be added — the V1 key is derived from
/// the account id alone, so a V1 file is effectively plaintext to anyone who
/// knows the account. It exists only so old files can be restored and
/// re-encrypted as V2.
pub mod legacy_v1 {
    use crate::cloud_backup::types::BackupBundle;
    use nostr::nips::nip44::v2::{decrypt_to_bytes, ConversationKey};
    use zeroize::Zeroizing;

    /// Salt used by the original (defective) derivation — kept verbatim so
    /// existing files still decrypt.
    const LEGACY_KEY_SALT: &[u8] = b"nostrblue-backup-v1";

    /// The original derivation: `HMAC-SHA256("nostrblue-backup-v1", sub)`.
    pub fn derive_key(sub: &str) -> Zeroizing<[u8; 32]> {
        use bitcoin_hashes::hmac::HmacEngine;
        use bitcoin_hashes::{sha256, Hash, HashEngine};
        let mut engine = HmacEngine::<sha256::HashEngine>::new(LEGACY_KEY_SALT);
        engine.input(sub.as_bytes());
        Zeroizing::new(engine.finalize().to_byte_array())
    }

    /// Decrypts a bare NIP-44 ciphertext under the legacy key.
    pub fn decrypt(ciphertext: &[u8], key: &[u8; 32]) -> Result<BackupBundle, String> {
        let conv_key = ConversationKey::new(*key);
        let json = Zeroizing::new(decrypt_to_bytes(&conv_key, ciphertext).map_err(|_| {
            "Legacy backup could not be decrypted (wrong account or corrupted file)".to_string()
        })?);
        serde_json::from_slice(&json[..])
            .map_err(|e| format!("Legacy backup payload is malformed: {e}"))
    }
}

/// Generate a fresh Nostr identity via OS CSPRNG (`Keys::generate`) and return
/// its NIP-49 encrypted recovery key (`ncryptsec1...`, encrypted with `passphrase`)
/// alongside its zeroized hex secret key for the encrypted Drive backup bundle.
pub fn generate_recovery_key(passphrase: &str) -> Result<(ZeroizeString, ZeroizeString), String> {
    validate_passphrase(passphrase)?;
    let keys = Keys::generate();
    let ncryptsec = nip49::encrypt_secret_key_with_security(
        keys.secret_key(),
        passphrase,
        KeySecurity::Medium,
    )
    .map_err(|e| e.to_string())?;
    let nsec_hex = ZeroizeString(keys.secret_key().to_secret_hex());
    Ok((ZeroizeString(ncryptsec), nsec_hex))
}

pub fn generate_auto_password() -> String {
    let bytes: [u8; 32] = rand::random();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery staple";
    const SUB: &str = "test-google-sub-12345";

    const SAMPLE_NSEC_HEX: &str =
        "3501454135014541350145413501453fefb02227e449e57cf4d3a3ce05378683";
    const OTHER_NSEC_HEX: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";

    fn sample_bundle() -> BackupBundle {
        let npub = derive_npub_for_nsec_hex(SAMPLE_NSEC_HEX).unwrap();
        BackupBundle {
            nsec_hex: ZeroizeString::from(SAMPLE_NSEC_HEX),
            nwc_uri: Some(ZeroizeString::from("nostr+walletconnect://test")),
            account_label: Some("test account".to_string()),
            created_at: 1_234_567_890,
            npub: Some(npub),
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn derive_backup_key_is_deterministic_per_salt_and_secret() {
        let salt = [7u8; 16];
        let again = derive_backup_key(PASS, &salt).unwrap();
        assert_eq!(&again[..], &derive_backup_key(PASS, &salt).unwrap()[..]);
        // A different salt or passphrase yields an unrelated key.
        assert_ne!(
            &again[..],
            &derive_backup_key(PASS, &[8u8; 16]).unwrap()[..]
        );
        assert_ne!(
            &again[..],
            &derive_backup_key("other passphrase", &salt).unwrap()[..]
        );
        assert_eq!(again.len(), 32);
    }

    #[test]
    fn v2_roundtrip_with_passphrase() {
        let bundle = sample_bundle();
        let envelope = seal_bundle_v2(&bundle, PASS, SUB).unwrap();
        assert_eq!(envelope.v, BACKUP_FORMAT_VERSION);
        assert_eq!(envelope.sub, SUB);
        assert_eq!(envelope.kdf, KdfParams::DEFAULT);
        assert_eq!(envelope.nonce.len(), 24);
        assert_eq!(envelope.salt.len(), 16);
        // Ciphertext carries the 16-byte Poly1305 tag.
        assert!(envelope.ciphertext.len() > 16);

        let file = encode_envelope_v2(&envelope).unwrap();
        let parsed = parse_envelope(&file).unwrap();
        assert!(!parsed.is_legacy());
        let opened = open_envelope(&parsed, PASS, SUB).unwrap();
        assert_eq!(opened, bundle);
    }

    #[test]
    fn v2_wrong_passphrase_fails() {
        let envelope = seal_bundle_v2(&sample_bundle(), PASS, SUB).unwrap();
        let err = open_bundle_v2(&envelope, "wrong horse battery staple", SUB).unwrap_err();
        assert!(err.contains("Wrong passphrase"), "{err}");
    }

    #[test]
    fn v2_ciphertext_cannot_be_moved_to_another_sub() {
        let envelope = seal_bundle_v2(&sample_bundle(), PASS, SUB).unwrap();

        // Signed in as another account: refused outright.
        let err = open_bundle_v2(&envelope, PASS, "attacker-sub").unwrap_err();
        assert!(err.contains("different Google account"), "{err}");

        // Attacker rewrites the file's `sub` to their own and uploads it to
        // their Drive: the plaintext check passes, the AEAD binding must not.
        let mut moved = envelope.clone();
        moved.sub = "attacker-sub".to_string();
        let err = open_bundle_v2(&moved, PASS, "attacker-sub").unwrap_err();
        assert!(err.contains("Wrong passphrase"), "{err}");

        // Any header edit (salt, nonce, kdf) is likewise rejected.
        let mut edited = envelope.clone();
        edited.nonce[0] ^= 0xff;
        assert!(open_bundle_v2(&edited, PASS, SUB).is_err());
        let mut edited = envelope.clone();
        edited.salt[0] ^= 0xff;
        assert!(open_bundle_v2(&edited, PASS, SUB).is_err());
        let mut edited = envelope.clone();
        edited.kdf.log_n = 16;
        assert!(open_bundle_v2(&edited, PASS, SUB).is_err());
        let mut edited = envelope.clone();
        edited.ciphertext[0] ^= 0x01;
        assert!(open_bundle_v2(&edited, PASS, SUB).is_err());
    }

    #[test]
    fn v2_fresh_salt_per_backup() {
        let a = seal_bundle_v2(&sample_bundle(), PASS, SUB).unwrap();
        let b = seal_bundle_v2(&sample_bundle(), PASS, SUB).unwrap();
        assert_ne!(a.salt, b.salt);
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    /// Reproduces a V1 file exactly the way the deleted writer did — the key
    /// from the OLD derivation, NIP-44 v2 with a random 32-byte nonce, base64 —
    /// and verifies P0-26: default `open_envelope` refuses silent downgrade,
    /// while explicit `open_legacy_v1_envelope` checks `npub` and strips `nwc_uri`.
    #[test]
    fn legacy_v1_refuses_silent_downgrade_and_strips_nwc_on_explicit_opt_in() {
        use bitcoin_hashes::hmac::HmacEngine;
        use bitcoin_hashes::{sha256, Hash, HashEngine};
        use nostr::nips::nip44::v2::{encrypt_to_bytes_with_nonce, ConversationKey};

        let bundle = sample_bundle();
        let expected_npub = derive_npub_for_nsec_hex(SAMPLE_NSEC_HEX).unwrap();
        let other_npub = derive_npub_for_nsec_hex(OTHER_NSEC_HEX).unwrap();
        let json = serde_json::to_vec(&bundle).unwrap();

        let mut engine = HmacEngine::<sha256::HashEngine>::new(b"nostrblue-backup-v1");
        engine.input(SUB.as_bytes());
        let old_key: [u8; 32] = engine.finalize().to_byte_array();
        assert_eq!(
            hex(&old_key),
            "dedfe3ff160d09093028800ea50d207e4816f6faf7de40acfd9c606a6eb35d90"
        );
        let legacy_file = base64::engine::general_purpose::STANDARD.encode(
            encrypt_to_bytes_with_nonce(&ConversationKey::new(old_key), &json, [3u8; 32]).unwrap(),
        );

        let parsed = parse_envelope(&legacy_file).unwrap();
        assert!(parsed.is_legacy());

        // P0-26: default passphrase restore MUST reject LegacyV1 (no silent downgrade).
        assert!(open_envelope(&parsed, "", SUB).is_err());
        let err = open_envelope(&parsed, PASS, SUB).unwrap_err();
        assert!(err.contains("legacy format (V1)"), "{err}");

        // Explicit legacy opt-in decrypts for the matching account + expected_npub,
        // reports `had_nwc_uri == true`, and ALWAYS strips `bundle.nwc_uri` to `None`.
        let preview =
            open_legacy_v1_envelope(&parsed, SUB, Some(&expected_npub)).unwrap();
        assert_eq!(preview.derived_npub, expected_npub);
        assert!(preview.had_nwc_uri);
        assert!(preview.bundle.nwc_uri.is_none());
        assert_eq!(preview.bundle.nsec_hex, bundle.nsec_hex);

        // Wrong Google sub or mismatched expected_npub must fail closed.
        assert!(open_legacy_v1_envelope(&parsed, "someone-else", Some(&expected_npub)).is_err());
        assert!(open_legacy_v1_envelope(&parsed, SUB, Some(&other_npub)).is_err());

        // Re-encrypting as V3 binds both sub and npub.
        let resealed = seal_bundle_v3(&preview.bundle, PASS, SUB, &expected_npub).unwrap();
        let reopened = open_bundle_v3(&resealed, PASS, SUB, Some(&expected_npub)).unwrap();
        assert_eq!(reopened, preview.bundle);
    }

    #[test]
    fn v3_roundtrip_and_npub_aad_binding() {
        let bundle = sample_bundle();
        let expected_npub = derive_npub_for_nsec_hex(SAMPLE_NSEC_HEX).unwrap();
        let other_npub = derive_npub_for_nsec_hex(OTHER_NSEC_HEX).unwrap();

        let envelope = seal_bundle_v3(&bundle, PASS, SUB, &expected_npub).unwrap();
        assert_eq!(envelope.v, BACKUP_FORMAT_VERSION_V3);
        assert_eq!(envelope.npub, expected_npub);

        let file = encode_envelope_v3(&envelope).unwrap();
        let parsed = parse_envelope(&file).unwrap();
        assert!(!parsed.is_legacy());
        assert_eq!(parsed.format_rank(), 3);

        let opened =
            open_envelope_for_npub(&parsed, PASS, SUB, Some(&expected_npub)).unwrap();
        assert_eq!(opened, bundle);

        // Swapping the Drive file under another account's npub fails before scrypt.
        let err = open_envelope_for_npub(&parsed, PASS, SUB, Some(&other_npub)).unwrap_err();
        assert!(err.contains("different Nostr account"), "{err}");

        // Editing the envelope's npub header to match the attacker's target fails AEAD.
        let mut tampered = envelope.clone();
        tampered.npub = other_npub.clone();
        let err = open_bundle_v3(&tampered, PASS, SUB, Some(&other_npub)).unwrap_err();
        assert!(err.contains("Wrong passphrase"), "{err}");

        // V2 restore with expected_npub also rejects mismatched keys without breaking valid V2.
        let v2_env = BackupEnvelope::V2(seal_bundle_v2(&bundle, PASS, SUB).unwrap());
        assert_eq!(
            open_envelope_for_npub(&v2_env, PASS, SUB, Some(&expected_npub)).unwrap(),
            bundle
        );
        assert!(open_envelope_for_npub(&v2_env, PASS, SUB, Some(&other_npub)).is_err());

        // Bundle whose declared `npub` mismatches `nsec_hex` is rejected.
        let mut bad_bundle = bundle.clone();
        bad_bundle.npub = Some(other_npub);
        assert!(verify_bundle_npub(&bad_bundle, None).is_err());
    }

    #[test]
    fn header_and_cpu_work_checks_reject_before_scrypt() {
        let bundle = sample_bundle();
        let npub = derive_npub_for_nsec_hex(SAMPLE_NSEC_HEX).unwrap();
        let mut env = seal_bundle_v3(&bundle, PASS, SUB, &npub).unwrap();

        // Inflated CPU work factor (124x default) is rejected immediately before scrypt.
        env.kdf = KdfParams {
            log_n: 16,
            r: 31,
            p: 16,
        };
        let err = open_bundle_v3(&env, PASS, SUB, Some(&npub)).unwrap_err();
        assert!(err.contains("CPU work budget"), "{err}");

        // Truncated ciphertext (< 16-byte Poly1305 tag) is rejected before scrypt even with huge KDF.
        let mut trunc = seal_bundle_v2(&bundle, PASS, SUB).unwrap();
        trunc.ciphertext.truncate(15);
        trunc.kdf = KdfParams {
            log_n: 17,
            r: 8,
            p: 1,
        };
        let err = open_bundle_v2(&trunc, PASS, SUB).unwrap_err();
        assert!(err.contains("truncated"), "{err}");

        // Wrong Google sub is rejected before scrypt even with huge KDF.
        let mut wrong_sub = seal_bundle_v2(&bundle, PASS, SUB).unwrap();
        wrong_sub.kdf = KdfParams {
            log_n: 17,
            r: 8,
            p: 1,
        };
        let err = open_bundle_v2(&wrong_sub, PASS, "other-sub").unwrap_err();
        assert!(err.contains("different Google account"), "{err}");
    }

    #[test]
    fn legacy_derivation_matches_old_hmac_vectors() {
        // Independent vectors: `printf 'user123' | openssl dgst -sha256 -hmac 'nostrblue-backup-v1'`
        assert_eq!(
            hex(&legacy_v1::derive_key("user123")[..]),
            "9bf6e220c770cee2b19c73737c9d20b9d6de6dbad6d8a787773eb1813f4fe742"
        );
        assert_eq!(
            hex(&legacy_v1::derive_key(SUB)[..]),
            "dedfe3ff160d09093028800ea50d207e4816f6faf7de40acfd9c606a6eb35d90"
        );
    }

    #[test]
    fn empty_or_weak_passphrase_refused() {
        let bundle = sample_bundle();
        for bad in ["", "   ", "\t\n", "short", "1234567"] {
            let err = seal_bundle_v2(&bundle, bad, SUB).unwrap_err();
            assert!(
                err.contains("required") || err.contains("at least"),
                "{bad:?}: {err}"
            );
        }
        // A V2 file can never have been sealed with a blank passphrase, so a
        // blank attempt to open one is reported as such, not as a decrypt error.
        let envelope = seal_bundle_v2(&bundle, PASS, SUB).unwrap();
        let err = open_bundle_v2(&envelope, "", SUB).unwrap_err();
        assert!(err.contains("required"), "{err}");
        // Exactly at the floor is accepted, and leading/trailing spaces are
        // part of the passphrase rather than trimmed away.
        assert!(seal_bundle_v2(&bundle, "12345678", SUB).is_ok());
        let spaced = seal_bundle_v2(&bundle, " 12345678 ", SUB).unwrap();
        assert!(open_bundle_v2(&spaced, "12345678", SUB).is_err());
        assert!(open_bundle_v2(&spaced, " 12345678 ", SUB).is_ok());
    }

    #[test]
    fn untrusted_kdf_params_rejected_before_derivation() {
        let envelope = seal_bundle_v2(&sample_bundle(), PASS, SUB).unwrap();
        for kdf in [
            KdfParams {
                log_n: 0,
                r: 8,
                p: 1,
            },
            KdfParams {
                log_n: 40,
                r: 8,
                p: 1,
            },
            KdfParams {
                log_n: 15,
                r: 0,
                p: 1,
            },
            KdfParams {
                log_n: 15,
                r: 8,
                p: 0,
            },
        ] {
            let mut tampered = envelope.clone();
            tampered.kdf = kdf;
            let err = open_bundle_v2(&tampered, PASS, SUB).unwrap_err();
            assert!(err.contains("Unsupported"), "{kdf:?}: {err}");
        }
    }

    #[test]
    fn envelope_parsing_distinguishes_versions() {
        // Not base64 at all.
        assert!(parse_envelope("not base64 !!").is_err());
        // Raw JSON with an unknown version is reported, not treated as legacy.
        let future = br#"{"v":4,"sub":"x"}"#;
        let err =
            parse_envelope(&base64::engine::general_purpose::STANDARD.encode(future)).unwrap_err();
        assert!(err.contains("Unsupported backup version 4"), "{err}");
        // Version 2 with a missing field is malformed.
        let malformed = br#"{"v":2,"sub":"x"}"#;
        assert!(
            parse_envelope(&base64::engine::general_purpose::STANDARD.encode(malformed))
                .unwrap_err()
                .contains("malformed")
        );
        // Version 3 with a missing field is malformed.
        let malformed_v3 = br#"{"v":3,"sub":"x"}"#;
        assert!(
            parse_envelope(&base64::engine::general_purpose::STANDARD.encode(malformed_v3))
                .unwrap_err()
                .contains("malformed")
        );
        // A legacy blob that happens to start with `{` still parses as legacy.
        let mut blob = vec![
            b'{', b'n', b'o', b't', b' ', b'j', b's', b'o', b'n', 1, 2, 3,
        ];
        blob.extend(std::iter::repeat_n(0u8, 40));
        let parsed =
            parse_envelope(&base64::engine::general_purpose::STANDARD.encode(blob)).unwrap();
        assert!(parsed.is_legacy());
    }

    #[test]
    fn debug_and_errors_never_carry_secrets() {
        let bundle = sample_bundle();
        let envelope = seal_bundle_v2(&bundle, PASS, SUB).unwrap();
        let rendered = format!("{envelope:?} {:?}", BackupEnvelope::V2(envelope.clone()));
        assert!(!rendered.contains(&bundle.nsec_hex[..]));
        assert!(!rendered.contains(PASS));
        assert!(!format!("{bundle:?}").contains(&bundle.nsec_hex[..]));
        // The wrong-passphrase error must not echo the passphrase that was tried.
        let err = open_bundle_v2(
            &seal_bundle_v2(&bundle, PASS, SUB).unwrap(),
            "definitely not it",
            SUB,
        )
        .unwrap_err();
        assert!(!err.contains("definitely"));
    }

    #[test]
    fn test_generate_recovery_key_roundtrips_nip49() {
        let (ncryptsec, nsec_hex) = generate_recovery_key(PASS).unwrap();
        assert!(nip49::is_ncryptsec(&ncryptsec));
        assert_eq!(nsec_hex.len(), 64);
        let recovered = nip49::decrypt_ncryptsec(&ncryptsec, PASS).unwrap();
        assert_eq!(recovered.secret_key().to_secret_hex(), &*nsec_hex);
        assert_eq!(format!("{ncryptsec:?}"), "[REDACTED]");
        assert_eq!(format!("{nsec_hex:?}"), "[REDACTED]");
    }
}
