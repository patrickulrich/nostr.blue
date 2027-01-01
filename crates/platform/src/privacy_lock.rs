//! Cross-platform Privacy Lock cryptographic verifier and native biometric bridge.
//!
//! - **PIN / Passphrase hashing**: Pure-Rust RFC 2104 HMAC-SHA256 + RFC 2898
//!   PBKDF2-HMAC-SHA256 (600,000 iterations, random 16-byte salt, 32-byte digest,
//!   constant-time comparison, zeroized intermediate buffers). Runs identically
//!   across Web WASM, Desktop, and Android without extra crate dependencies.
//! - **Biometrics & notification redaction**: On Android (`mobile_platform`),
//!   calls pure AndroidX `dev.dioxus.main.BiometricLockHelper` via JNI (zero GMS,
//!   shared identically between FOSS and Google Play builds).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Default PBKDF2-HMAC-SHA256 iteration count (OWASP recommendation).
pub const PBKDF2_ITERATIONS: u32 = 600_000;

/// Upper safety cap on PBKDF2 iterations accepted during verification to prevent
/// CPU denial-of-service from malformed local storage.
pub const MAX_PBKDF2_ITERATIONS: u32 = 5_000_000;

/// Random salt length in bytes.
pub const SALT_LEN: usize = 16;

/// Derived verifier digest length in bytes.
pub const HASH_LEN: usize = 32;

/// Minimum character count for a Privacy Lock PIN or passphrase.
pub const MIN_SECRET_LEN: usize = 4;

/// Maximum UTF-8 byte length for a Privacy Lock PIN or passphrase.
pub const MAX_SECRET_LEN: usize = 256;

const CREDENTIAL_VERSION: u8 = 1;
const HMAC_BLOCK_SIZE: usize = 64;

#[cfg(all(feature = "mobile_platform", target_os = "android"))]
const BIOMETRIC_HELPER_CLASS: &str = "dev.dioxus.main.BiometricLockHelper";

/// Salted PBKDF2-HMAC-SHA256 verifier persisted on device for Privacy Lock.
///
/// Stores only the random salt, iteration count, and derived verifier digest —
/// never the plaintext PIN or passphrase.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyLockCredential {
    pub version: u8,
    pub iterations: u32,
    pub salt_hex: String,
    pub hash_hex: String,
}

/// Constant-time equality comparison for equal-length byte slices.
#[inline]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Prepare pre-hashed inner (`ipad`) and outer (`opad`) SHA-256 midstates for
/// RFC 2104 HMAC-SHA256 so repeated PBKDF2 iterations skip re-hashing the key block.
fn prepare_hmac_sha256(key: &[u8]) -> (Sha256, Sha256) {
    let mut k_block = Zeroizing::new([0u8; HMAC_BLOCK_SIZE]);
    if key.len() > HMAC_BLOCK_SIZE {
        let hashed: [u8; 32] = Sha256::digest(key).into();
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = Zeroizing::new([0u8; HMAC_BLOCK_SIZE]);
    let mut opad = Zeroizing::new([0u8; HMAC_BLOCK_SIZE]);
    for ((ip, op), &kb) in ipad.iter_mut().zip(opad.iter_mut()).zip(k_block.iter()) {
        *ip = kb ^ 0x36;
        *op = kb ^ 0x5c;
    }

    let mut inner_base = Sha256::new();
    inner_base.update(*ipad);

    let mut outer_base = Sha256::new();
    outer_base.update(*opad);

    (inner_base, outer_base)
}

#[inline]
fn hmac_sha256_prepared(inner_base: &Sha256, outer_base: &Sha256, data: &[u8]) -> [u8; 32] {
    let mut inner = inner_base.clone();
    inner.update(data);
    let inner_hash: [u8; 32] = inner.finalize().into();

    let mut outer = outer_base.clone();
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Pure-Rust RFC 2898 PBKDF2-HMAC-SHA256 key derivation into `output`.
pub fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    output: &mut [u8],
) -> Result<(), String> {
    if iterations == 0 || iterations > MAX_PBKDF2_ITERATIONS {
        return Err(format!(
            "Invalid PBKDF2 iteration count: must be within 1..={MAX_PBKDF2_ITERATIONS}"
        ));
    }
    if output.is_empty() {
        return Err("PBKDF2 output buffer must not be empty".to_string());
    }

    let (inner_base, outer_base) = prepare_hmac_sha256(password);
    let block_count = output.len().div_ceil(HASH_LEN);
    if block_count > u32::MAX as usize {
        return Err("PBKDF2 output length exceeds RFC 2898 limit".to_string());
    }

    let mut u = Zeroizing::new([0u8; HASH_LEN]);
    let mut t = Zeroizing::new([0u8; HASH_LEN]);

    for block_idx in 1..=(block_count as u32) {
        // U_1 = PRF(Password, Salt || INT_32_BE(i))
        let mut inner = inner_base.clone();
        inner.update(salt);
        inner.update(block_idx.to_be_bytes());
        let inner_hash: [u8; 32] = inner.finalize().into();

        let mut outer = outer_base.clone();
        outer.update(inner_hash);
        *u = outer.finalize().into();
        *t = *u;

        // U_2 .. U_c
        for _ in 1..iterations {
            *u = hmac_sha256_prepared(&inner_base, &outer_base, u.as_ref());
            for (tb, ub) in t.iter_mut().zip(u.iter()) {
                *tb ^= *ub;
            }
        }

        let offset = (block_idx as usize - 1) * HASH_LEN;
        let take = (output.len() - offset).min(HASH_LEN);
        output[offset..offset + take].copy_from_slice(&t[..take]);
    }

    Ok(())
}

/// Validate and hash a user-chosen PIN or passphrase using PBKDF2-HMAC-SHA256
/// with [`PBKDF2_ITERATIONS`] (600,000) and a fresh 16-byte CSPRNG salt.
pub fn hash_pin_or_passphrase(secret: &str) -> Result<PrivacyLockCredential, String> {
    hash_pin_or_passphrase_with_iterations(secret, PBKDF2_ITERATIONS)
}

/// Hash a PIN or passphrase with an explicit iteration count (useful for unit tests
/// and future parameter upgrades).
pub fn hash_pin_or_passphrase_with_iterations(
    secret: &str,
    iterations: u32,
) -> Result<PrivacyLockCredential, String> {
    if secret.trim().is_empty() || secret.chars().count() < MIN_SECRET_LEN {
        return Err(format!(
            "PIN or passphrase must be at least {MIN_SECRET_LEN} characters."
        ));
    }
    if secret.len() > MAX_SECRET_LEN {
        return Err(format!(
            "PIN or passphrase must be at most {MAX_SECRET_LEN} bytes."
        ));
    }

    let mut salt = [0u8; SALT_LEN];
    getrandom::getrandom(&mut salt)
        .map_err(|e| format!("Failed to generate random Privacy Lock salt: {e}"))?;

    let mut derived = Zeroizing::new([0u8; HASH_LEN]);
    pbkdf2_hmac_sha256(secret.as_bytes(), &salt, iterations, derived.as_mut())?;

    Ok(PrivacyLockCredential {
        version: CREDENTIAL_VERSION,
        iterations,
        salt_hex: hex::encode(salt),
        hash_hex: hex::encode(*derived),
    })
}

/// Verify a candidate PIN or passphrase against a stored [`PrivacyLockCredential`]
/// using constant-time digest comparison.
pub fn verify_pin_or_passphrase(secret: &str, cred: &PrivacyLockCredential) -> bool {
    if cred.version != CREDENTIAL_VERSION
        || cred.iterations == 0
        || cred.iterations > MAX_PBKDF2_ITERATIONS
        || secret.is_empty()
        || secret.len() > MAX_SECRET_LEN
    {
        return false;
    }

    let Ok(salt) = hex::decode(cred.salt_hex.trim()) else {
        return false;
    };
    let Ok(expected) = hex::decode(cred.hash_hex.trim()) else {
        return false;
    };
    if salt.len() != SALT_LEN || expected.len() != HASH_LEN {
        return false;
    }

    let mut derived = Zeroizing::new([0u8; HASH_LEN]);
    if pbkdf2_hmac_sha256(secret.as_bytes(), &salt, cred.iterations, derived.as_mut()).is_err() {
        return false;
    }

    constant_time_eq(derived.as_ref(), &expected)
}

/// Returns `true` when device biometric or system credential authentication is
/// available on the current platform (AndroidX Biometric on Android; `false` on
/// Web and Linux Desktop).
pub fn is_biometric_available() -> bool {
    #[cfg(all(feature = "mobile_platform", target_os = "android"))]
    {
        use crate::android_jni::{find_app_class, jni_err, with_attached_env};
        use jni::objects::{JValue, JValueGen};

        with_attached_env(|env, context| {
            let class = find_app_class(env, context, BIOMETRIC_HELPER_CLASS)
                .ok_or_else(|| format!("Failed to find {BIOMETRIC_HELPER_CLASS}"))?;
            match env.call_static_method(
                &class,
                "isBiometricAvailable",
                "(Landroid/content/Context;)Z",
                &[JValue::Object(context)],
            ) {
                Ok(JValueGen::Bool(v)) => Ok(v != 0),
                Ok(_) => Ok(false),
                Err(e) => Err(jni_err(env, e)),
            }
        })
        .unwrap_or_else(|e| {
            log::debug!("Biometric availability check failed: {e}");
            false
        })
    }
    #[cfg(not(all(feature = "mobile_platform", target_os = "android")))]
    {
        false
    }
}

/// Prompt the user for native biometric / device credential authentication.
///
/// Blocking on Android (marshals `BiometricPrompt` to the Android UI thread and
/// awaits completion). Call [`authenticate_biometric_async`] from async UI tasks
/// to keep the executor responsive.
pub fn authenticate_biometric(title: &str, subtitle: &str) -> Result<bool, String> {
    #[cfg(all(feature = "mobile_platform", target_os = "android"))]
    {
        use crate::android_jni::{find_app_class, jni_err, with_attached_env};
        use jni::objects::{JObject, JValue, JValueGen};

        with_attached_env(|env, context| {
            let helper_class = find_app_class(env, context, BIOMETRIC_HELPER_CLASS)
                .ok_or_else(|| format!("Failed to find {BIOMETRIC_HELPER_CLASS}"))?;
            let j_title = env.new_string(title).map_err(|e| jni_err(env, e))?;
            let j_subtitle = env.new_string(subtitle).map_err(|e| jni_err(env, e))?;

            let raw_ctx = ndk_context::android_context().context();
            let raw_obj = if raw_ctx.is_null() {
                JObject::null()
            } else {
                // SAFETY: `ndk_context` owns the current Activity/Context handle for
                // the Activity lifecycle; we only borrow it within this JNI call.
                unsafe { JObject::from_raw(raw_ctx.cast()) }
            };
            let is_fragment_activity = if !raw_obj.is_null() {
                match find_app_class(env, context, "androidx.fragment.app.FragmentActivity") {
                    Some(fa_cls) => match env.is_instance_of(&raw_obj, &fa_cls) {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = jni_err(env, e);
                            false
                        }
                    },
                    None => false,
                }
            } else {
                false
            };

            let outcome = if is_fragment_activity {
                env.call_static_method(
                    &helper_class,
                    "authenticateBlocking",
                    "(Landroidx/fragment/app/FragmentActivity;Ljava/lang/String;Ljava/lang/String;)Z",
                    &[
                        JValue::Object(&raw_obj),
                        JValue::Object(&j_title),
                        JValue::Object(&j_subtitle),
                    ],
                )
            } else {
                env.call_static_method(
                    &helper_class,
                    "authenticateWithActiveActivityBlocking",
                    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z",
                    &[
                        JValue::Object(context),
                        JValue::Object(&j_title),
                        JValue::Object(&j_subtitle),
                    ],
                )
            };

            match outcome {
                Ok(JValueGen::Bool(v)) => Ok(v != 0),
                Ok(_) => Ok(false),
                Err(e) => Err(jni_err(env, e)),
            }
        })
    }
    #[cfg(not(all(feature = "mobile_platform", target_os = "android")))]
    {
        let _ = (title, subtitle);
        Err("Biometric authentication is not available on this platform.".to_string())
    }
}

/// Async wrapper around [`authenticate_biometric`] that offloads blocking native
/// biometric prompts onto `tokio::task::spawn_blocking`.
pub async fn authenticate_biometric_async(title: String, subtitle: String) -> Result<bool, String> {
    #[cfg(feature = "native")]
    {
        tokio::task::spawn_blocking(move || authenticate_biometric(&title, &subtitle))
            .await
            .map_err(|e| format!("Biometric authentication task failed: {e}"))?
    }
    #[cfg(not(feature = "native"))]
    {
        authenticate_biometric(&title, &subtitle)
    }
}

/// Persist the device-local Android notification redaction flag in
/// `SharedPreferences("nostr_blue_privacy_lock")` so `NotificationRelayService`
/// and push bridges redact message previews and disable inline `RemoteInput`
/// replies whenever Privacy Lock is active and locked.
///
/// No-op on non-Android platforms.
pub fn sync_android_lock_redaction_flag(locked: bool) {
    #[cfg(all(feature = "mobile_platform", target_os = "android"))]
    {
        use crate::android_jni::{find_app_class, jni_err, with_attached_env};
        use jni::objects::JValue;

        if let Err(e) = with_attached_env(|env, context| {
            let helper_class = find_app_class(env, context, BIOMETRIC_HELPER_CLASS)
                .ok_or_else(|| format!("Failed to find {BIOMETRIC_HELPER_CLASS}"))?;
            env.call_static_method(
                &helper_class,
                "setLockedForNotificationRedaction",
                "(Landroid/content/Context;Z)V",
                &[JValue::Object(context), JValue::Bool(u8::from(locked))],
            )
            .map_err(|e| jni_err(env, e))?;
            Ok(())
        }) {
            log::debug!("sync_android_lock_redaction_flag({locked}) failed: {e}");
        }
    }
    #[cfg(not(all(feature = "mobile_platform", target_os = "android")))]
    {
        let _ = locked;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_hmac_sha256_matches_standard_vectors() {
        // RFC 6070 / OpenSSL PBKDF2-HMAC-SHA256 test vectors.
        let mut out32 = [0u8; 32];

        pbkdf2_hmac_sha256(b"password", b"salt", 1, &mut out32).expect("iter=1");
        assert_eq!(
            hex::encode(out32),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );

        pbkdf2_hmac_sha256(b"password", b"salt", 2, &mut out32).expect("iter=2");
        assert_eq!(
            hex::encode(out32),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );

        pbkdf2_hmac_sha256(b"password", b"salt", 4096, &mut out32).expect("iter=4096");
        assert_eq!(
            hex::encode(out32),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );

        // Multi-block output (40 bytes -> 2 SHA-256 blocks).
        let mut out40 = [0u8; 40];
        pbkdf2_hmac_sha256(
            b"passwordPASSWORDpassword",
            b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
            4096,
            &mut out40,
        )
        .expect("multi-block 40 bytes");
        assert_eq!(
            hex::encode(out40),
            "348c89dbcbd32b2f32d814b8116e84cf2b17347ebc1800181c4e2a1fb8dd53e1c635518c7dac47e9"
        );

        // Key exceeding the 64-byte HMAC-SHA256 block size.
        let long_key = vec![b'k'; 80];
        pbkdf2_hmac_sha256(&long_key, b"long-key-salt", 2, &mut out32).expect("long key");
        assert_eq!(
            hex::encode(out32),
            "305fae213deeee1f79408eaa4fe0f3527e3bf8e370123d0c39727883a0e4331f"
        );
    }

    #[test]
    fn hash_and_verify_round_trip_and_wrong_pin_rejected() {
        let cred = hash_pin_or_passphrase("847291").expect("hash 6-digit PIN");
        assert_eq!(cred.version, 1);
        assert_eq!(cred.iterations, PBKDF2_ITERATIONS);
        assert_eq!(cred.salt_hex.len(), SALT_LEN * 2);
        assert_eq!(cred.hash_hex.len(), HASH_LEN * 2);

        assert!(verify_pin_or_passphrase("847291", &cred));
        assert!(!verify_pin_or_passphrase("847292", &cred));
        assert!(!verify_pin_or_passphrase("84729", &cred));
        assert!(!verify_pin_or_passphrase("", &cred));
    }

    #[test]
    fn random_salts_produce_distinct_digests_and_enforce_length_limits() {
        let c1 = hash_pin_or_passphrase_with_iterations("correct-horse", 100).expect("c1");
        let c2 = hash_pin_or_passphrase_with_iterations("correct-horse", 100).expect("c2");
        assert_ne!(c1.salt_hex, c2.salt_hex, "each credential must use a fresh salt");
        assert_ne!(c1.hash_hex, c2.hash_hex, "salted digests must differ");
        assert!(verify_pin_or_passphrase("correct-horse", &c1));
        assert!(verify_pin_or_passphrase("correct-horse", &c2));

        assert!(hash_pin_or_passphrase("123").is_err(), "too short");
        assert!(hash_pin_or_passphrase("    ").is_err(), "whitespace-only");
        let oversized = "a".repeat(MAX_SECRET_LEN + 1);
        assert!(hash_pin_or_passphrase(&oversized).is_err(), "too long");
    }

    #[test]
    fn verify_rejects_malformed_or_unsupported_credentials() {
        let valid = hash_pin_or_passphrase_with_iterations("998877", 100).expect("valid");

        let mut bad_ver = valid.clone();
        bad_ver.version = 2;
        assert!(!verify_pin_or_passphrase("998877", &bad_ver));

        let mut zero_iter = valid.clone();
        zero_iter.iterations = 0;
        assert!(!verify_pin_or_passphrase("998877", &zero_iter));

        let mut huge_iter = valid.clone();
        huge_iter.iterations = MAX_PBKDF2_ITERATIONS + 1;
        assert!(!verify_pin_or_passphrase("998877", &huge_iter));

        let mut short_salt = valid.clone();
        short_salt.salt_hex = "abcd".to_string();
        assert!(!verify_pin_or_passphrase("998877", &short_salt));

        let mut bad_hex = valid;
        bad_hex.hash_hex = "zzzz".to_string();
        assert!(!verify_pin_or_passphrase("998877", &bad_hex));
    }

    #[test]
    fn constant_time_eq_handles_equal_unequal_and_mismatched_lengths() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(constant_time_eq(b"", b""));
    }
}
