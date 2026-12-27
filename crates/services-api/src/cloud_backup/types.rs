//! Cloud-backup data types.
//!
//! Two layers live here: the **plaintext payload** a backup carries
//! ([`BackupBundle`] — the account's secrets) and the **envelope** that
//! protects it at rest. The current envelope is [`BackupBundleV2`]
//! (passphrase-derived key, account-bound AEAD). The pre-passphrase format is
//! represented only by [`BackupEnvelope::LegacyV1`], which exists solely so old
//! files can be read and re-encrypted; nothing produces it anymore.

use serde::{Deserialize, Serialize};
use std::fmt;

pub use nostrblue_protocol::zeroize_string::ZeroizeString;

/// Version marker written in every current envelope.
pub const BACKUP_FORMAT_VERSION: u8 = 2;

/// scrypt cost parameters, recorded in each backup so the reader derives the
/// key exactly the way the writer did.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfParams {
    /// log2 of `N` (CPU/memory cost).
    pub log_n: u8,
    /// Block size.
    pub r: u32,
    /// Parallelism.
    pub p: u32,
}

impl KdfParams {
    /// N = 2^15, r = 8, p = 1 — 32 MiB of scratch memory, ~100–300 ms natively.
    pub const DEFAULT: Self = Self {
        log_n: 15,
        r: 8,
        p: 1,
    };

    /// Upper bounds a reader accepts from an untrusted file. They exist so a
    /// tampered file cannot make the client allocate an unbounded scrypt
    /// scratch space; raising the work factor in a future format version needs
    /// these raised too.
    pub const MAX_LOG_N: u8 = 22;
    pub const MAX_R: u32 = 32;
    pub const MAX_P: u32 = 16;
    /// 256 MiB ceiling on the scratch space a file may ask for.
    pub const MAX_MEMORY_BYTES: u64 = 1 << 28;

    /// Rejects parameters outside the bounds a reader will honour.
    pub fn validate(&self) -> Result<(), String> {
        if self.log_n == 0 || self.log_n > Self::MAX_LOG_N {
            return Err(format!(
                "Unsupported backup KDF cost (log_n = {})",
                self.log_n
            ));
        }
        if self.r == 0 || self.r > Self::MAX_R {
            return Err(format!(
                "Unsupported backup KDF block size (r = {})",
                self.r
            ));
        }
        if self.p == 0 || self.p > Self::MAX_P {
            return Err(format!(
                "Unsupported backup KDF parallelism (p = {})",
                self.p
            ));
        }
        if self.memory_bytes() > Self::MAX_MEMORY_BYTES {
            return Err("Backup KDF cost exceeds the supported memory budget".to_string());
        }
        Ok(())
    }

    /// Scratch memory scrypt needs for these parameters: `128 · r · (N + p)`.
    pub fn memory_bytes(&self) -> u64 {
        let n = 1u64 << self.log_n;
        128u64
            .saturating_mul(u64::from(self.r))
            .saturating_mul(n.saturating_add(u64::from(self.p)))
    }
}

/// The plaintext payload inside every backup version: the account's secrets.
/// `Debug` is redacted; the secret fields are zeroized on drop.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct BackupBundle {
    pub nsec_hex: ZeroizeString,
    pub nwc_uri: Option<ZeroizeString>,
    pub account_label: Option<String>,
    pub created_at: u64,
}

impl fmt::Debug for BackupBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupBundle")
            .field("nsec_hex", &"[REDACTED]")
            .field("nwc_uri", &self.nwc_uri.as_ref().map(|_| "[REDACTED]"))
            .field("account_label", &self.account_label)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Version 2 envelope: the payload is sealed with XChaCha20-Poly1305 under a
/// key derived from the user's passphrase (scrypt, [`KdfParams`]) and a random
/// per-backup `salt`. The AEAD associated data is bound to `sub`, so the
/// ciphertext cannot be replayed under another account.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct BackupBundleV2 {
    /// Always [`BACKUP_FORMAT_VERSION`].
    pub v: u8,
    /// Google account id the backup belongs to (the associated-data binding).
    pub sub: String,
    pub kdf: KdfParams,
    pub salt: [u8; 16],
    pub nonce: [u8; 24],
    /// XChaCha20-Poly1305 ciphertext with the 16-byte tag appended.
    pub ciphertext: Vec<u8>,
}

impl fmt::Debug for BackupBundleV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupBundleV2")
            .field("v", &self.v)
            .field("sub", &self.sub)
            .field("kdf", &self.kdf)
            .field("salt", &format_args!("[{} bytes]", self.salt.len()))
            .field("nonce", &format_args!("[{} bytes]", self.nonce.len()))
            .field("ciphertext", &"[REDACTED]")
            .finish()
    }
}

/// A backup file as downloaded, parsed far enough to know its version.
#[derive(Clone, PartialEq)]
pub enum BackupEnvelope {
    /// Pre-passphrase format: bare NIP-44 ciphertext under a key derived from
    /// the account id alone. **Read-only** — never written since V2.
    LegacyV1 {
        ciphertext: Vec<u8>,
    },
    V2(BackupBundleV2),
}

impl BackupEnvelope {
    /// `true` for files written before passphrases existed.
    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::LegacyV1 { .. })
    }
}

impl fmt::Debug for BackupEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LegacyV1 { ciphertext } => f
                .debug_struct("LegacyV1")
                .field(
                    "ciphertext",
                    &format_args!("[REDACTED; {} bytes]", ciphertext.len()),
                )
                .finish(),
            Self::V2(envelope) => f.debug_tuple("V2").field(envelope).finish(),
        }
    }
}

/// Outcome of a restore. `legacy` tells the UI the file must be re-encrypted
/// with a passphrase.
#[derive(Clone, PartialEq)]
pub struct RestoredBackup {
    pub bundle: BackupBundle,
    pub legacy: bool,
}

impl fmt::Debug for RestoredBackup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestoredBackup")
            .field("bundle", &self.bundle)
            .field("legacy", &self.legacy)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackupEntry {
    pub file_id: String,
    pub npub: String,
    pub modified_time: Option<String>,
    pub display_name: Option<String>,
    pub picture: Option<String>,
}

/// Google sign-in result. The OAuth access token is a secret: it is zeroized
/// on drop and redacted from `Debug`.
#[derive(Clone, PartialEq)]
pub struct GoogleAuthResult {
    pub sub: String,
    pub access_token: ZeroizeString,
}

impl fmt::Debug for GoogleAuthResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAuthResult")
            .field("sub", &self.sub)
            .field("access_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum GoogleBackupState {
    #[default]
    Idle,
    SigningIn,
    CheckingDrive,
    Choose {
        entries: Vec<BackupEntry>,
        auth: GoogleAuthResult,
    },
    NoBackup(GoogleAuthResult),
    ImportKey {
        auth: GoogleAuthResult,
        nsec_input: ZeroizeString,
        error: Option<String>,
    },
    ShowRecoveryKey {
        auth: GoogleAuthResult,
        /// NIP-49 encrypted private key (`ncryptsec1...`) protected by `passphrase`.
        ncryptsec: ZeroizeString,
        /// Raw hex secret key uploaded into the encrypted Drive `BackupBundle` once confirmed.
        nsec_hex: ZeroizeString,
        /// Encrypts the backup uploaded once the user confirms they saved their recovery key.
        passphrase: ZeroizeString,
    },
    Working,
    Done {
        is_new_account: bool,
    },
    Error(String),
}

impl GoogleBackupState {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle | Self::Done { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(bytes: [u8; N]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn default_kdf_params_are_the_decided_cost() {
        let kdf = KdfParams::DEFAULT;
        assert_eq!((kdf.log_n, kdf.r, kdf.p), (15, 8, 1));
        assert_eq!(kdf.memory_bytes(), 128 * 8 * (32768 + 1));
        assert!(kdf.validate().is_ok());
    }

    #[test]
    fn kdf_params_reject_what_an_untrusted_file_may_claim() {
        assert!(KdfParams {
            log_n: 0,
            r: 8,
            p: 1
        }
        .validate()
        .is_err());
        assert!(KdfParams {
            log_n: 40,
            r: 8,
            p: 1
        }
        .validate()
        .is_err());
        assert!(KdfParams {
            log_n: 23,
            r: 8,
            p: 1
        }
        .validate()
        .is_err());
        assert!(KdfParams {
            log_n: 15,
            r: 0,
            p: 1
        }
        .validate()
        .is_err());
        assert!(KdfParams {
            log_n: 15,
            r: 8,
            p: 0
        }
        .validate()
        .is_err());
        assert!(KdfParams {
            log_n: 15,
            r: 8,
            p: 17
        }
        .validate()
        .is_err());
        // Within the per-field bounds but over the memory budget.
        assert!(KdfParams {
            log_n: 22,
            r: 32,
            p: 16
        }
        .validate()
        .is_err());
        // A modest future bump still reads.
        assert!(KdfParams {
            log_n: 17,
            r: 8,
            p: 1
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn memory_bytes_saturates_instead_of_wrapping() {
        let absurd = KdfParams {
            log_n: 63,
            r: u32::MAX,
            p: u32::MAX,
        };
        assert_eq!(absurd.memory_bytes(), u64::MAX);
    }

    #[test]
    fn bundle_debug_redacts_every_secret() {
        let bundle = BackupBundle {
            nsec_hex: ZeroizeString::from("SECRET-NSEC"),
            nwc_uri: Some(ZeroizeString::from("SECRET-NWC")),
            account_label: Some("alice".to_string()),
            created_at: 7,
        };
        let rendered = format!("{bundle:?}");
        assert!(!rendered.contains("SECRET-NSEC"));
        assert!(!rendered.contains("SECRET-NWC"));
        assert!(rendered.contains("alice"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn bundle_json_shape_is_unchanged_from_v1() {
        let bundle = BackupBundle {
            nsec_hex: ZeroizeString::from("00"),
            nwc_uri: None,
            account_label: None,
            created_at: 1234567890,
        };
        let json = serde_json::to_string(&bundle).unwrap();
        assert_eq!(
            json,
            r#"{"nsec_hex":"00","nwc_uri":null,"account_label":null,"created_at":1234567890}"#
        );
        let back: BackupBundle = serde_json::from_str(&json).unwrap();
        assert_eq!(back, bundle);
    }

    #[test]
    fn v2_envelope_serde_roundtrip_and_redacted_debug() {
        let envelope = BackupBundleV2 {
            v: BACKUP_FORMAT_VERSION,
            sub: "account-a".to_string(),
            kdf: KdfParams::DEFAULT,
            salt: [0x11; 16],
            nonce: [0x22; 24],
            ciphertext: vec![9, 9, 9, 9],
        };
        let json = serde_json::to_string(&envelope).unwrap();
        assert!(json.contains(r#""v":2"#));
        assert!(json.contains(r#""sub":"account-a""#));
        let back: BackupBundleV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(back, envelope);

        let rendered = format!("{envelope:?}");
        assert!(rendered.contains("account-a"));
        assert!(!rendered.contains(&hex(envelope.salt)));
        // Ciphertext bytes are not leaked via Debug.
        assert!(!rendered.contains("[9, 9, 9, 9]"));
    }

    #[test]
    fn envelope_flags_legacy() {
        let legacy = BackupEnvelope::LegacyV1 {
            ciphertext: vec![1, 2, 3],
        };
        let current = BackupEnvelope::V2(BackupBundleV2 {
            v: BACKUP_FORMAT_VERSION,
            sub: String::new(),
            kdf: KdfParams::DEFAULT,
            salt: [0; 16],
            nonce: [0; 24],
            ciphertext: Vec::new(),
        });
        assert!(legacy.is_legacy());
        assert!(!current.is_legacy());
        assert!(!format!("{legacy:?}").contains("[1, 2, 3]"));
    }

    #[test]
    fn google_auth_result_debug_redacts_token() {
        let auth = GoogleAuthResult {
            sub: "sub-123".to_string(),
            access_token: ZeroizeString::from("ya29.SECRET-TOKEN"),
        };
        let rendered = format!("{auth:?}");
        assert!(rendered.contains("sub-123"));
        assert!(!rendered.contains("SECRET-TOKEN"));
    }

    #[test]
    fn backup_state_debug_redacts_secrets() {
        let auth = GoogleAuthResult {
            sub: "sub".to_string(),
            access_token: ZeroizeString::from("TOKEN"),
        };
        let states = [
            GoogleBackupState::ImportKey {
                auth: auth.clone(),
                nsec_input: ZeroizeString::from("nsec1SECRET"),
                error: None,
            },
            GoogleBackupState::ShowRecoveryKey {
                auth,
                ncryptsec: ZeroizeString::from("ncryptsec1SENSITIVE"),
                nsec_hex: ZeroizeString::from("deadbeefSECRET"),
                passphrase: ZeroizeString::from("PASSSECRET"),
            },
        ];
        for state in states {
            let rendered = format!("{state:?}");
            assert!(!rendered.contains("SECRET"), "{rendered}");
            assert!(!rendered.contains("TOKEN"), "{rendered}");
            assert!(!rendered.contains("SENSITIVE"), "{rendered}");
        }
    }
}
