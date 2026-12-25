//! Pure-Rust RFC 9420 (MLS) + Marmot Nostr transport engine (`nostrblue-protocol`).
//!
//! Implements the current Marmot protocol profile on top of OpenMLS (`0.10.0-rc.2`
//! with `extensions-draft`), compiling identically across Web (WASM), Linux Desktop,
//! and Android:
//!
//! - **Identity & Proofs**: Raw 32-byte x-only secp256k1 `BasicCredential` +
//!   mandatory `0x8009` (`marmot.member.account-identity-proof.v2`) 104-byte
//!   Schnorr authorization over an unpublished canonical `kind 450` event.
//! - **KeyPackages (`kind 30443`)**: Addressable slots advertising non-default
//!   MLS extensions (`0x0006`), proposals (`0x0008`, `0x000a`), private-use
//!   application components (`0x8001`..`0x800c`), and draft-10 `0x0004`
//!   last-resort support.
//! - **GroupContext State (`AppDataDictionary` `0x0006`)**: Canonical RFC 9000
//!   QUIC-varint components `0x0001` (required components), `0x8001` (group
//!   profile), `0x8003` (admin policy), `0x8004` (Nostr routing), `0x800c`
//!   (group lifecycle), plus read-only compatibility fallback for legacy
//!   `0xF2EE` groups.
//! - **Welcomes (`kind 444` inside NIP-59 `1059`)**: Strict `e` XOR `i` tag
//!   validation + required `relays` tag.
//! - **Group Events (`kind 445`)**: `PURE_PLAINTEXT_WIRE_FORMAT_POLICY` for MLS
//!   handshakes (enabling `SelfRemove`), `PrivateMessage` for application events,
//!   outer `ChaCha20-Poly1305` keyed by `MLS-Exporter("marmot", b"group-event", 32)`
//!   with fresh ephemeral secp256k1 keys per event, strict `["h", ...]` (+ opt
//!   `["expiration", ...]`) tags, past-epoch exporter key retention, and strict
//!   6-field inner `MarmotAppEvent` (`kind 9`/`7`/`5`/`1009`) verification.
//! - **Publish-Before-Apply**: Commits are staged without advancing local epoch
//!   state until ≥1 group relay confirms `OK`, with clean rollback via
//!   `abort_pending_commit`.


use openmls::prelude::{Ciphersuite, CredentialWithKey};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::OpenMlsProvider;
use std::collections::HashMap;
use zeroize::{Zeroize, Zeroizing};

pub mod convergence;
mod groups;
mod messages;
mod storage;
#[cfg(test)]
mod tests;
mod types;
mod welcomes;

pub use nostrblue_protocol::local_blob::{open_local_blob, seal_local_blob, LOCAL_BLOB_PREFIX};
pub use types::*;

/// Addressable Marmot KeyPackage kind (MIP-00).
pub const KIND_KEY_PACKAGE: u16 = 30443;

/// Legacy regular Marmot KeyPackage kind accepted read-only when reading older peers.
pub const KIND_LEGACY_KEY_PACKAGE: u16 = 443;

/// Marmot Welcome rumor kind delivered inside a NIP-59 kind-1059 gift wrap (MIP-02).
pub const KIND_WELCOME_RUMOR: u16 = 444;

/// Marmot encrypted group event kind (MIP-03).
pub const KIND_GROUP_MESSAGE: u16 = 445;

/// Unpublished canonical event kind signed to produce `0x8009` AccountIdentityProofV2.
pub const KIND_ACCOUNT_IDENTITY_PROOF: u16 = 450;

/// Inner application event kinds encrypted inside MLS ApplicationMessages.
pub const KIND_INNER_CHAT_RUMOR: u16 = 9;
pub const KIND_INNER_REACTION: u16 = 7;
pub const KIND_INNER_DELETE: u16 = 5;
pub const KIND_INNER_EDIT: u16 = 1009;
pub const KIND_INNER_SYSTEM: u16 = 1210;

/// Legacy custom MLS GroupContext extension ID (read-only backwards compatibility).
pub const MARMOT_GROUP_DATA_EXT_TYPE: u16 = 0xF2EE;

/// MLS `AppDataDictionary` component IDs (`0x0006`).
pub const COMP_APP_COMPONENTS: u16 = 0x0001;
pub const COMP_SAFE_AAD: u16 = 0x0002;
pub const COMP_GROUP_PROFILE: u16 = 0x8001;
pub const COMP_GROUP_ADMIN_POLICY: u16 = 0x8003;
pub const COMP_NOSTR_ROUTING: u16 = 0x8004;
pub const COMP_ENCRYPTED_MEDIA_V1: u16 = 0x8008;
pub const COMP_ACCOUNT_IDENTITY_PROOF_V2: u16 = 0x8009;
pub const COMP_ENCRYPTED_MEDIA_V2: u16 = 0x800b;
pub const COMP_GROUP_LIFECYCLE: u16 = 0x800c;

/// Private-use components advertised by `nostr.blue` LeafNodes and kind-30443 KeyPackages.
pub const SUPPORTED_PRIVATE_APP_COMPONENTS: &[u16] = &[
    COMP_GROUP_PROFILE,
    COMP_GROUP_ADMIN_POLICY,
    COMP_NOSTR_ROUTING,
    COMP_ENCRYPTED_MEDIA_V1,
    COMP_ACCOUNT_IDENTITY_PROOF_V2,
    COMP_ENCRYPTED_MEDIA_V2,
    COMP_GROUP_LIFECYCLE,
];

/// Components required in newly created GroupContexts (`0x0001`).
///
/// NOTE: `0x800b` (`COMP_ENCRYPTED_MEDIA_V2`) is intentionally omitted here
/// unless an `EncryptedMediaPolicyV2` dictionary entry is also written (MDK
/// rejects any group requiring `0x800b` without a matching dict entry). It
/// remains advertised in [`SUPPORTED_PRIVATE_APP_COMPONENTS`].
pub const REQUIRED_GROUP_APP_COMPONENTS: &[u16] = &[
    COMP_GROUP_PROFILE,
    COMP_GROUP_ADMIN_POLICY,
    COMP_NOSTR_ROUTING,
    COMP_ACCOUNT_IDENTITY_PROOF_V2,
    COMP_GROUP_LIFECYCLE,
];

/// MLS Exporter label & contexts for Marmot.
pub const EXPORTER_LABEL: &str = "marmot";
pub const EXPORTER_CONTEXT: &[u8] = b"group-event";
pub const EXPORTER_MEDIA_CONTEXT: &[u8] = b"encrypted-media";

/// Default Marmot ciphersuite (`0x0001`).
pub const DEFAULT_CIPHERSUITE: Ciphersuite =
    Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

const ACCOUNT_IDENTITY_PROOF_DOMAIN: &str = "marmot.account-identity-proof.v2";
const ACCOUNT_IDENTITY_PROOF_CONTENT: &str = "Authorize this MLS leaf key for my Marmot account";
const ACCOUNT_IDENTITY_PROOF_V2_LEN: usize = 32 + 8 + 64;
const MAX_NIP01_TIMESTAMP: u64 = (1_u64 << 53) - 1;

const GROUP_PROFILE_NAME_MAX_LEN: usize = 256;
const GROUP_PROFILE_DESCRIPTION_MAX_LEN: usize = 4096;
const NOSTR_ROUTING_MAX_RELAYS: usize = 16;
const NOSTR_RELAY_URL_MAX_LEN: usize = 512;
const NOSTR_RELAY_VECTOR_MAX_LEN: usize = NOSTR_ROUTING_MAX_RELAYS * (NOSTR_RELAY_URL_MAX_LEN + 2);

const NONCE_LEN: usize = 12;
const AEAD_TAG_LEN: usize = 16;
const MIN_SEALED_GROUP_BYTES: usize = NONCE_LEN + AEAD_TAG_LEN;
const GROUP_DATA_VERSION: u16 = 1;

const DEFAULT_MAX_PAST_EPOCHS: usize = 16;
const DEFAULT_OUT_OF_ORDER_TOLERANCE: u32 = 100;
const DEFAULT_MAX_FORWARD_DISTANCE: u32 = 1000;
const MAX_RETAINED_EXPORTER_EPOCHS: usize = 16;
/// Number of epochs to keep accepting delayed events addressed to a prior
/// rotated `0x8004` `nostr_group_id` (matches MDK's 5-epoch route retention).
const MAX_RETAINED_PAST_ROUTE_EPOCHS: u64 = 5;
/// Grace window (24h) before superseded `last_resort` KeyPackage private keys
/// are deleted from OpenMLS storage so concurrent invites still decrypt.
pub const RETIRED_KP_GRACE_SECS: u64 = 24 * 60 * 60;
/// KeyPackage lifetime advertised on published kind-30443 events (30 days).
pub const KEY_PACKAGE_LIFETIME_SECS: u64 = 30 * 24 * 60 * 60;
/// Maximum persisted handled Welcome wrap IDs retained in the engine snapshot.
const MAX_HANDLED_WELCOME_IDS: usize = 512;

/// Maximum integer representable as an RFC 9000 QUIC variable-length integer (`2^62 - 1`).
pub const MAX_QUIC_VARINT: u64 = (1u64 << 62) - 1;


/// Pair of `(epoch, 32-byte zeroizing exporter secret)` for media encryption/decryption.
pub type EpochSecretEntry = (u64, Zeroizing<[u8; 32]>);
/// Map of `mls_group_id_hex -> retained epoch secrets`.
pub(super) type RetainedEpochKeys = HashMap<String, Vec<EpochSecretEntry>>;

/// Core RFC 9420 OpenMLS + Marmot Nostr transport engine for one Nostr identity.
pub struct MarmotEngine {
    identity_pubkey_hex: String,
    identity_pubkey_bytes: [u8; 32],
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    credential_with_key: CredentialWithKey,
    /// Signed 104-byte `0x8009` AccountIdentityProofV2 binding this leaf key to
    /// `identity_pubkey_bytes`.
    account_identity_proof_v2: Option<Vec<u8>>,
    /// Map from `mls_group_id_hex` -> `MarmotGroupData`.
    group_index: HashMap<String, MarmotGroupData>,
    /// O(1) index mapping active AND retained-past `nostr_group_id_hex` (`h`-tag)
    /// -> `mls_group_id_hex`.
    nostr_route_index: HashMap<String, String>,
    /// Prior rotated `0x8004` `(rotated_at_epoch, old_nostr_group_id_hex)` routes
    /// retained for [`MAX_RETAINED_PAST_ROUTE_EPOCHS`] epochs per group.
    past_nostr_routes: HashMap<String, Vec<(u64, String)>>,
    /// Retained past-epoch `"group-event"` 32-byte zeroizing exporter keys per group.
    retained_group_event_keys: RetainedEpochKeys,
    /// Retained past-epoch `"encrypted-media"` 32-byte zeroizing exporter secrets per group.
    retained_media_keys: RetainedEpochKeys,
    /// Per-group live convergence state (epoch anchors, commit history, app
    /// witnesses, competing branches, and mandatory post-reorg rotation gate).
    convergence: HashMap<String, convergence::GroupConvergenceState>,
    /// Metadata captured at `stage_*` time so `commit_pending` records exact
    /// commit priority and SHA-256 wire digest alongside the OwnCommit checkpoint.
    staged_commit_meta: HashMap<String, (convergence::CommitOrderingPriority, [u8; 32])>,
    /// Stable random per-device `d`-slot ID for addressable kind-30443 KeyPackages
    /// so multiple devices of the same Nostr account never overwrite each other.
    kp_slot_id: String,
    /// Most recently published KeyPackageRef hex (scheduled for 24h GC on rotation).
    active_kp_ref_hex: Option<String>,
    /// Superseded `(kp_ref_hex, retire_at_unix_secs)` awaiting 24h grace-window GC.
    retired_key_packages: Vec<(String, u64)>,
    /// Bounded FIFO of accepted/dismissed Welcome wrap event IDs so replayed
    /// Welcomes never resurface or overwrite active group state across restarts.
    handled_welcome_ids: Vec<String>,
}

impl Drop for MarmotEngine {
    fn drop(&mut self) {
        self.identity_pubkey_bytes.zeroize();
        if let Some(ref mut proof) = self.account_identity_proof_v2 {
            proof.zeroize();
        }
        if let Ok(mut values) = self.provider.storage().values.write() {
            for (_, mut v) in values.drain() {
                v.zeroize();
            }
        }
    }
}

