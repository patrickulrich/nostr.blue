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

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use nostr::event::{
    Event, EventBuilder, EventId, FinalizeEvent, FinalizeUnsignedEvent, Kind, Signature, Tag, Tags,
    UnsignedEvent,
};
use nostr::key::{Keys, PublicKey};
use nostr::types::Timestamp;
use openmls::component::ComponentData;
use openmls::extensions::{
    AppDataDictionary, AppDataDictionaryExtension, Extension, ExtensionType, Extensions,
    RequiredCapabilitiesExtension,
};
use openmls::group::{
    GroupContext, MlsGroup, MlsGroupCreateConfig, MlsGroupJoinConfig, StagedCommit, StagedWelcome,
    PURE_PLAINTEXT_WIRE_FORMAT_POLICY,
};
use openmls::key_packages::KeyPackage;
use openmls::messages::proposals::{AppDataUpdateOperation, AppDataUpdateProposal};
use openmls::prelude::{
    BasicCredential, Capabilities, Ciphersuite, Credential, CredentialType, CredentialWithKey,
    GroupId, LeafNode, LeafNodeIndex, LeafNodeParameters, MlsMessageBodyIn, MlsMessageIn,
    MlsMessageOut, ProcessedMessageContent, Proposal, ProposalOrRefType, ProposalType,
    ProtocolMessage, ProtocolVersion, QueuedProposal, Sender, SenderRatchetConfiguration,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::random::OpenMlsRand;
use openmls_traits::OpenMlsProvider;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use tls_codec::{
    Deserialize as TlsDeserializeTrait, DeserializeBytes, Serialize as TlsSerializeTrait, VLBytes,
};
use url::Url;
use zeroize::Zeroizing;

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
pub const COMP_GROUP_PROFILE: u16 = 0x8001;
pub const COMP_GROUP_ADMIN_POLICY: u16 = 0x8003;
pub const COMP_NOSTR_ROUTING: u16 = 0x8004;
pub const COMP_MESSAGE_RETENTION: u16 = 0x8005;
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

/// Private-use components required in newly created GroupContexts.
pub const REQUIRED_GROUP_APP_COMPONENTS: &[u16] = &[
    COMP_GROUP_PROFILE,
    COMP_GROUP_ADMIN_POLICY,
    COMP_NOSTR_ROUTING,
    COMP_ACCOUNT_IDENTITY_PROOF_V2,
    COMP_ENCRYPTED_MEDIA_V2,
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

/// Maximum integer representable as an RFC 9000 QUIC variable-length integer (`2^62 - 1`).
pub const MAX_QUIC_VARINT: u64 = (1u64 << 62) - 1;

// ---------------------------------------------------------------------------
// RFC 9000 QUIC varint & AppDataDictionary component codecs
// ---------------------------------------------------------------------------

pub fn encode_quic_varint(value: u64, out: &mut Vec<u8>) -> Result<(), String> {
    if value > MAX_QUIC_VARINT {
        return Err(format!(
            "QUIC varint value {value} exceeds maximum {MAX_QUIC_VARINT}"
        ));
    }
    if value < 64 {
        out.push(value as u8);
    } else if value < 16_384 {
        out.extend_from_slice(&(0x4000 | value as u16).to_be_bytes());
    } else if value < 1_073_741_824 {
        out.extend_from_slice(&(0x8000_0000 | value as u32).to_be_bytes());
    } else {
        out.extend_from_slice(&(0xC000_0000_0000_0000 | value).to_be_bytes());
    }
    Ok(())
}

pub fn decode_quic_varint(bytes: &[u8]) -> Result<(u64, usize), String> {
    let first = *bytes.first().ok_or("missing QUIC varint")?;
    let width = 1usize << (first >> 6);
    if bytes.len() < width {
        return Err("truncated QUIC varint".into());
    }
    let mut value = (first & 0x3f) as u64;
    for byte in &bytes[1..width] {
        value = (value << 8) | u64::from(*byte);
    }
    let minimal_width = if value < 64 {
        1
    } else if value < 16_384 {
        2
    } else if value < 1_073_741_824 {
        4
    } else {
        8
    };
    if width != minimal_width {
        return Err("non-canonical QUIC varint length".into());
    }
    Ok((value, width))
}

fn encode_var_bytes(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    encode_quic_varint(bytes.len() as u64, out)?;
    out.extend_from_slice(bytes);
    Ok(())
}

fn decode_var_bytes(cursor: &mut &[u8], max_len: usize, label: &str) -> Result<Vec<u8>, String> {
    let (len, prefix_len) =
        decode_quic_varint(cursor).map_err(|e| format!("{label} length decode failed: {e}"))?;
    let len = usize::try_from(len).map_err(|_| format!("{label} length is too large"))?;
    if len > max_len {
        return Err(format!("{label} exceeds maximum length"));
    }
    let end = prefix_len
        .checked_add(len)
        .ok_or_else(|| format!("{label} length overflow"))?;
    if cursor.len() < end {
        return Err(format!("{label} is truncated"));
    }
    let out = cursor[prefix_len..end].to_vec();
    *cursor = &cursor[end..];
    Ok(out)
}

/// Encode `ComponentsList` (`0x0001`): `varint(2*n) || sorted unique u16_be`.
pub fn encode_components_list(ids: &BTreeSet<u16>) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + ids.len() * 2);
    encode_quic_varint((ids.len() * 2) as u64, &mut out).expect("component list length fits");
    for id in ids {
        out.extend_from_slice(&id.to_be_bytes());
    }
    out
}

pub fn decode_components_list(bytes: &[u8]) -> Result<BTreeSet<u16>, String> {
    let (len, prefix_len) = decode_quic_varint(bytes)?;
    let len = usize::try_from(len).map_err(|_| "component list length too large")?;
    let end = prefix_len
        .checked_add(len)
        .ok_or("component list length overflow")?;
    if end != bytes.len() {
        return Err("component list has trailing bytes".into());
    }
    if len % 2 != 0 {
        return Err("component list byte length must be even".into());
    }
    let mut ids = BTreeSet::new();
    let mut prev: Option<u16> = None;
    for chunk in bytes[prefix_len..end].as_chunks::<2>().0 {
        let id = u16::from_be_bytes(*chunk);
        if !ids.insert(id) {
            return Err("component list contains duplicate ids".into());
        }
        if prev.is_some_and(|p| id < p) {
            return Err("component list is not sorted".into());
        }
        prev = Some(id);
    }
    Ok(ids)
}

/// Encode `marmot.group.profile.v1` (`0x8001`).
pub fn encode_group_profile_v1(name: &str, description: &str) -> Result<Vec<u8>, String> {
    if name.len() > GROUP_PROFILE_NAME_MAX_LEN {
        return Err(format!(
            "group profile name exceeds {GROUP_PROFILE_NAME_MAX_LEN} bytes"
        ));
    }
    if description.len() > GROUP_PROFILE_DESCRIPTION_MAX_LEN {
        return Err(format!(
            "group profile description exceeds {GROUP_PROFILE_DESCRIPTION_MAX_LEN} bytes"
        ));
    }
    let mut out = Vec::new();
    encode_var_bytes(name.as_bytes(), &mut out)?;
    encode_var_bytes(description.as_bytes(), &mut out)?;
    Ok(out)
}

pub fn decode_group_profile_v1(bytes: &[u8]) -> Result<(String, String), String> {
    let mut cursor = bytes;
    let name_bytes = decode_var_bytes(&mut cursor, GROUP_PROFILE_NAME_MAX_LEN, "group name")?;
    let desc_bytes = decode_var_bytes(
        &mut cursor,
        GROUP_PROFILE_DESCRIPTION_MAX_LEN,
        "group description",
    )?;
    if !cursor.is_empty() {
        return Err("group profile component has trailing bytes".into());
    }
    let name =
        String::from_utf8(name_bytes).map_err(|e| format!("group profile name invalid utf8: {e}"))?;
    let description = String::from_utf8(desc_bytes)
        .map_err(|e| format!("group profile description invalid utf8: {e}"))?;
    Ok((name, description))
}

/// Encode `marmot.group.admin-policy.v1` (`0x8003`): `varint(32*n) || sorted unique 32B pubkeys`.
pub fn encode_admin_policy_v1(admins: &[[u8; 32]]) -> Result<Vec<u8>, String> {
    let mut sorted = admins.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Err("admin policy must contain at least one admin".into());
    }
    let byte_len = sorted.len() * 32;
    let mut out = Vec::with_capacity(byte_len + 4);
    encode_quic_varint(byte_len as u64, &mut out)?;
    for pk in &sorted {
        out.extend_from_slice(pk);
    }
    Ok(out)
}

pub fn decode_admin_policy_v1(bytes: &[u8]) -> Result<Vec<[u8; 32]>, String> {
    let (len, prefix_len) = decode_quic_varint(bytes)?;
    let len = usize::try_from(len).map_err(|_| "admin policy length too large")?;
    let end = prefix_len
        .checked_add(len)
        .ok_or("admin policy length overflow")?;
    if end != bytes.len() {
        return Err("admin policy has trailing bytes".into());
    }
    if len == 0 || len % 32 != 0 {
        return Err("admin policy must contain one or more 32-byte keys".into());
    }
    let mut out = Vec::with_capacity(len / 32);
    let mut prev: Option<[u8; 32]> = None;
    for chunk in bytes[prefix_len..end].as_chunks::<32>().0 {
        let pk = *chunk;
        if prev.is_some_and(|p| pk <= p) {
            return Err("admin policy keys must be strictly sorted and unique".into());
        }
        prev = Some(pk);
        out.push(pk);
    }
    Ok(out)
}

/// Validate a Nostr relay URL for `marmot.transport.nostr.routing.v1` (`0x8004`).
pub fn validate_nostr_relay_url(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > NOSTR_RELAY_URL_MAX_LEN {
        return Err(format!("invalid relay URL length: {raw}"));
    }
    let parsed = Url::parse(raw).map_err(|e| format!("invalid relay URL `{raw}`: {e}"))?;
    match parsed.scheme() {
        "wss" => Ok(()),
        "ws" => {
            let host = parsed.host_str().unwrap_or_default();
            if host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]" {
                Ok(())
            } else {
                Err(format!("plaintext ws:// relay URL must be loopback: {raw}"))
            }
        }
        other => Err(format!("unsupported relay scheme `{other}` in `{raw}`")),
    }
}

/// Canonicalize, validate, sort, and deduplicate relay URLs for routing (`0x8004`).
pub fn canonicalize_routing_relays(relays: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = relays
        .iter()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    for relay in &out {
        validate_nostr_relay_url(relay)?;
    }
    out.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    out.dedup();
    if out.is_empty() {
        return Err("Nostr routing component requires at least one relay URL".into());
    }
    if out.len() > NOSTR_ROUTING_MAX_RELAYS {
        out.truncate(NOSTR_ROUTING_MAX_RELAYS);
    }
    Ok(out)
}

/// Encode `marmot.transport.nostr.routing.v1` (`0x8004`).
pub fn encode_nostr_routing_v1(
    nostr_group_id: [u8; 32],
    relays: &[String],
) -> Result<Vec<u8>, String> {
    let canonical = canonicalize_routing_relays(relays)?;
    let mut relay_entries = Vec::new();
    for relay in &canonical {
        encode_var_bytes(relay.as_bytes(), &mut relay_entries)?;
    }
    let mut out = Vec::with_capacity(32 + relay_entries.len() + 8);
    out.extend_from_slice(&nostr_group_id);
    encode_var_bytes(&relay_entries, &mut out)?;
    Ok(out)
}

pub fn decode_nostr_routing_v1(bytes: &[u8]) -> Result<([u8; 32], Vec<String>), String> {
    if bytes.len() < 32 {
        return Err("Nostr routing component missing 32-byte nostr_group_id".into());
    }
    let mut nostr_group_id = [0u8; 32];
    nostr_group_id.copy_from_slice(&bytes[..32]);
    let mut cursor = &bytes[32..];
    let relay_vec = decode_var_bytes(&mut cursor, NOSTR_RELAY_VECTOR_MAX_LEN, "Nostr relay vector")?;
    if !cursor.is_empty() {
        return Err("Nostr routing component has trailing bytes".into());
    }
    let mut relay_cursor = relay_vec.as_slice();
    let mut relays = Vec::new();
    while !relay_cursor.is_empty() {
        if relays.len() == NOSTR_ROUTING_MAX_RELAYS {
            return Err("Nostr routing component exceeds max relay count".into());
        }
        let raw = decode_var_bytes(&mut relay_cursor, NOSTR_RELAY_URL_MAX_LEN, "Nostr relay URL")?;
        let s = String::from_utf8(raw).map_err(|e| format!("Nostr relay URL invalid utf8: {e}"))?;
        validate_nostr_relay_url(&s)?;
        relays.push(s);
    }
    if relays.is_empty() {
        return Err("Nostr routing component must contain at least one relay".into());
    }
    let mut sorted = relays.clone();
    sorted.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    sorted.dedup();
    if sorted != relays {
        return Err("Nostr relay URLs must be sorted and unique".into());
    }
    Ok((nostr_group_id, relays))
}

/// Authenticated group lifecycle state (`0x800c` `marmot.group.lifecycle.v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupLifecycle {
    #[default]
    Active,
    Disbanded,
}

pub fn encode_group_lifecycle_v1(state: GroupLifecycle) -> Vec<u8> {
    vec![match state {
        GroupLifecycle::Active => 0,
        GroupLifecycle::Disbanded => 1,
    }]
}

pub fn decode_group_lifecycle_v1(bytes: &[u8]) -> Result<GroupLifecycle, String> {
    match bytes {
        [0] => Ok(GroupLifecycle::Active),
        [1] => Ok(GroupLifecycle::Disbanded),
        [] => Err("group lifecycle state is empty".into()),
        [_] => Err("group lifecycle state is unknown".into()),
        _ => Err("group lifecycle state has trailing bytes".into()),
    }
}

// ---------------------------------------------------------------------------
// Account Identity Proof v2 (0x8009, unpublished kind 450)
// ---------------------------------------------------------------------------

/// Build the canonical unpublished `kind 450` event whose BIP-340 Schnorr
/// signature binds an MLS Ed25519 leaf signature public key to a Nostr account.
pub fn build_account_identity_proof_event(
    account_pubkey: PublicKey,
    mls_signature_public_key: &[u8],
    created_at: u64,
) -> Result<UnsignedEvent, String> {
    if created_at > MAX_NIP01_TIMESTAMP {
        return Err("account identity proof timestamp exceeds NIP-01 maximum".into());
    }
    let cs = u16::from(DEFAULT_CIPHERSUITE);
    let sig_scheme = DEFAULT_CIPHERSUITE.signature_algorithm() as u16;
    let tags = [
        Tag::custom("d", [ACCOUNT_IDENTITY_PROOF_DOMAIN.to_string()]),
        Tag::custom(
            "component",
            [format!("0x{COMP_ACCOUNT_IDENTITY_PROOF_V2:04x}")],
        ),
        Tag::custom("ciphersuite", [format!("0x{cs:04x}")]),
        Tag::custom("signature_scheme", [format!("0x{sig_scheme:04x}")]),
        Tag::custom("mls_signature_key", [hex::encode(mls_signature_public_key)]),
    ];
    let mut unsigned = EventBuilder::new(
        Kind::Custom(KIND_ACCOUNT_IDENTITY_PROOF),
        ACCOUNT_IDENTITY_PROOF_CONTENT,
    )
    .tags(tags)
    .custom_created_at(Timestamp::from(created_at))
    .finalize_unsigned(account_pubkey);
    unsigned.ensure_id();
    Ok(unsigned)
}

/// Validate a signed `kind 450` proof event and pack it into the exact
/// 104-byte `0x8009` component payload (`pubkey[32] || created_at_be[8] || sig[64]`).
pub fn encode_account_identity_proof_v2(
    signed_event: &Event,
    mls_signature_public_key: &[u8],
) -> Result<Vec<u8>, String> {
    let created_at = signed_event.created_at.as_secs();
    let expected = build_account_identity_proof_event(
        signed_event.pubkey,
        mls_signature_public_key,
        created_at,
    )?;
    let expected_id = expected
        .id
        .ok_or_else(|| "proof event id missing".to_string())?;
    if signed_event.id != expected_id {
        return Err("signed proof event does not match canonical kind-450 proof request".into());
    }
    signed_event
        .verify()
        .map_err(|e| format!("invalid kind-450 account identity proof signature: {e}"))?;

    let mut out = Vec::with_capacity(ACCOUNT_IDENTITY_PROOF_V2_LEN);
    out.extend_from_slice(&signed_event.pubkey.to_bytes());
    out.extend_from_slice(&created_at.to_be_bytes());
    out.extend_from_slice(&signed_event.sig.to_bytes());
    debug_assert_eq!(out.len(), ACCOUNT_IDENTITY_PROOF_V2_LEN);
    Ok(out)
}

/// Verify a 104-byte `0x8009` AccountIdentityProofV2 component against the
/// expected 32-byte account pubkey and leaf Ed25519 signature public key.
pub fn verify_account_identity_proof_v2(
    proof_bytes: &[u8],
    expected_account_pk: &[u8; 32],
    mls_signature_public_key: &[u8],
) -> Result<u64, String> {
    if proof_bytes.len() != ACCOUNT_IDENTITY_PROOF_V2_LEN {
        return Err(format!(
            "0x8009 proof must be exactly {ACCOUNT_IDENTITY_PROOF_V2_LEN} bytes, got {}",
            proof_bytes.len()
        ));
    }
    if &proof_bytes[..32] != expected_account_pk {
        return Err("0x8009 proof pubkey does not match leaf BasicCredential identity".into());
    }
    let created_at = u64::from_be_bytes(
        proof_bytes[32..40]
            .try_into()
            .expect("8-byte timestamp slice"),
    );
    let sig = Signature::from_slice(&proof_bytes[40..104])
        .map_err(|e| format!("invalid Schnorr signature bytes in 0x8009 proof: {e}"))?;
    let account_pk = PublicKey::from_slice(expected_account_pk)
        .map_err(|e| format!("invalid account pubkey in 0x8009 proof: {e}"))?;
    let unsigned =
        build_account_identity_proof_event(account_pk, mls_signature_public_key, created_at)?;
    let signed = unsigned
        .add_signature(sig)
        .map_err(|e| format!("0x8009 assemble kind-450 event for verification: {e}"))?;
    signed
        .verify()
        .map_err(|e| format!("0x8009 account identity proof verification failed: {e}"))?;
    Ok(created_at)
}

// ---------------------------------------------------------------------------
// Group metadata & inner MarmotAppEvent types
// ---------------------------------------------------------------------------

/// Legacy Marmot leaf account-identity-proof extension type (`0xF2F1`).
pub const LEGACY_ACCOUNT_IDENTITY_PROOF_EXT_TYPE: u16 = 0xF2F1;
/// Legacy `0xF2F1` account identity proof format version.
const LEGACY_ACCOUNT_IDENTITY_PROOF_VERSION: u8 = 2;

/// Protocol profile of a Marmot group or leaf (`0x0006` current vs `0xF2EE` legacy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupProtocolProfile {
    Current,
    Legacy,
}

/// Verify a legacy `0xF2F1` account-identity-proof extension payload against
/// the leaf's 32-byte account pubkey and MLS Ed25519 signature public key.
///
/// Format: `version(1: 2) || ciphersuite(2 BE) || signature_scheme(2 BE) ||
/// account_identity(32) || mls_sig_key_len(2 BE) || mls_sig_key || sig(64)`.
pub fn verify_legacy_account_identity_proof_f2f1(
    proof_bytes: &[u8],
    expected_account_pk: &[u8; 32],
    mls_signature_public_key: &[u8],
) -> Result<(), String> {
    if proof_bytes.len() < 1 + 2 + 2 + 32 + 2 + 64 {
        return Err(format!(
            "0xF2F1 legacy proof truncated ({} bytes)",
            proof_bytes.len()
        ));
    }
    let version = proof_bytes[0];
    if version != LEGACY_ACCOUNT_IDENTITY_PROOF_VERSION {
        return Err(format!(
            "0xF2F1 legacy proof unsupported version {version}"
        ));
    }
    let ciphersuite = u16::from_be_bytes([proof_bytes[1], proof_bytes[2]]);
    let sig_scheme = u16::from_be_bytes([proof_bytes[3], proof_bytes[4]]);
    if &proof_bytes[5..37] != expected_account_pk {
        return Err(
            "0xF2F1 legacy proof pubkey does not match leaf BasicCredential identity".into(),
        );
    }
    let key_len = u16::from_be_bytes([proof_bytes[37], proof_bytes[38]]) as usize;
    let expected_len = 39 + key_len + 64;
    if proof_bytes.len() != expected_len {
        return Err(format!(
            "0xF2F1 legacy proof length mismatch (expected {expected_len}, got {})",
            proof_bytes.len()
        ));
    }
    let key_slice = &proof_bytes[39..39 + key_len];
    if key_slice != mls_signature_public_key {
        return Err("0xF2F1 legacy proof MLS signature key does not match leaf key".into());
    }
    let sig = Signature::from_slice(&proof_bytes[39 + key_len..expected_len])
        .map_err(|e| format!("invalid Schnorr signature bytes in 0xF2F1 proof: {e}"))?;
    let account_pk = PublicKey::from_slice(expected_account_pk)
        .map_err(|e| format!("invalid account pubkey in 0xF2F1 proof: {e}"))?;
    let tags = [
        Tag::custom("d", [ACCOUNT_IDENTITY_PROOF_DOMAIN.to_string()]),
        Tag::custom(
            "extension",
            [format!("0x{LEGACY_ACCOUNT_IDENTITY_PROOF_EXT_TYPE:04x}")],
        ),
        Tag::custom(
            "version",
            [LEGACY_ACCOUNT_IDENTITY_PROOF_VERSION.to_string()],
        ),
        Tag::custom("ciphersuite", [ciphersuite.to_string()]),
        Tag::custom("signature_scheme", [sig_scheme.to_string()]),
        Tag::custom("mls_signature_key", [hex::encode(mls_signature_public_key)]),
    ];
    let mut unsigned = EventBuilder::new(Kind::Custom(KIND_ACCOUNT_IDENTITY_PROOF), "")
        .tags(tags)
        .custom_created_at(Timestamp::zero())
        .finalize_unsigned(account_pk);
    unsigned.ensure_id();
    let signed = unsigned
        .add_signature(sig)
        .map_err(|e| format!("0xF2F1 assemble kind-450 event for verification: {e}"))?;
    signed
        .verify()
        .map_err(|e| format!("0xF2F1 legacy account identity proof verification failed: {e}"))?;
    Ok(())
}

/// Group metadata decoded from current `AppDataDictionary` (`0x0006`) or legacy `0xF2EE`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupData {
    pub version: u16,
    pub nostr_group_id: [u8; 32],
    pub name: String,
    pub description: String,
    pub admin_pubkeys: Vec<String>,
    pub relays: Vec<String>,
    #[serde(default)]
    pub lifecycle: GroupLifecycle,
    #[serde(default)]
    pub encrypted_media_v2: bool,
}

impl MarmotGroupData {
    /// Hex-encoded 32-byte Nostr routing group ID used in kind-445 `h` tags.
    pub fn nostr_group_id_hex(&self) -> String {
        hex::encode(self.nostr_group_id)
    }

    /// Serialize into legacy MIP-01 TLS-codec bytes (`0xF2EE`). Retained for tests
    /// and legacy interop decoding.
    pub fn encode_tls(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.version
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode version: {e}"))?;
        out.extend_from_slice(&self.nostr_group_id);
        VLBytes::new(self.name.as_bytes().to_vec())
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode name: {e}"))?;
        VLBytes::new(self.description.as_bytes().to_vec())
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode description: {e}"))?;

        let admin_bytes: Vec<VLBytes> = self
            .admin_pubkeys
            .iter()
            .map(|pk| {
                hex::decode(pk)
                    .map(VLBytes::new)
                    .unwrap_or_else(|_| VLBytes::new(pk.as_bytes().to_vec()))
            })
            .collect();
        admin_bytes
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode admins: {e}"))?;

        let relay_bytes: Vec<VLBytes> = self
            .relays
            .iter()
            .map(|r| VLBytes::new(r.as_bytes().to_vec()))
            .collect();
        relay_bytes
            .tls_serialize(&mut out)
            .map_err(|e| format!("encode relays: {e}"))?;
        Ok(out)
    }

    /// Decode from legacy MIP-01 TLS-codec bytes (`0xF2EE`).
    pub fn decode_tls(bytes: &[u8]) -> Result<Self, String> {
        let (version, rest) =
            u16::tls_deserialize_bytes(bytes).map_err(|e| format!("decode version: {e}"))?;
        if rest.len() < 32 {
            return Err("marmot group data truncated before nostr_group_id".to_string());
        }
        let mut nostr_group_id = [0u8; 32];
        nostr_group_id.copy_from_slice(&rest[..32]);
        let rest = &rest[32..];

        let (name_vl, rest) =
            VLBytes::tls_deserialize_bytes(rest).map_err(|e| format!("decode name: {e}"))?;
        let (desc_vl, rest) =
            VLBytes::tls_deserialize_bytes(rest).map_err(|e| format!("decode description: {e}"))?;
        let (admins_vl, rest) = Vec::<VLBytes>::tls_deserialize_bytes(rest)
            .map_err(|e| format!("decode admins: {e}"))?;
        let (relays_vl, _) = Vec::<VLBytes>::tls_deserialize_bytes(rest)
            .map_err(|e| format!("decode relays: {e}"))?;

        let name = String::from_utf8(name_vl.into())
            .map_err(|e| format!("invalid utf8 group name: {e}"))?;
        let description = String::from_utf8(desc_vl.into())
            .map_err(|e| format!("invalid utf8 group description: {e}"))?;
        let admin_pubkeys = admins_vl
            .into_iter()
            .map(|v| {
                let b: Vec<u8> = v.into();
                if b.len() == 32 {
                    hex::encode(b)
                } else {
                    String::from_utf8_lossy(&b).into_owned()
                }
            })
            .collect();
        let relays = relays_vl
            .into_iter()
            .filter_map(|v| String::from_utf8(v.into()).ok())
            .collect();

        Ok(Self {
            version,
            nostr_group_id,
            name,
            description,
            admin_pubkeys,
            relays,
            lifecycle: GroupLifecycle::Active,
            encrypted_media_v2: false,
        })
    }
}

/// Strict 6-field inner MLS application event JSON (`MarmotAppEvent`).
///
/// Rejects `sig` and any unknown fields (`deny_unknown_fields`), requires
/// canonical computed NIP-01 `id`, and authenticates `pubkey` against the MLS
/// leaf credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarmotAppEvent {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
}

impl MarmotAppEvent {
    /// Build a canonical inner application rumor with a computed NIP-01 `id`.
    pub fn build(
        sender_pk: PublicKey,
        kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
        created_at: u64,
    ) -> Result<Self, String> {
        let parsed_tags: Vec<Tag> = tags
            .iter()
            .filter_map(|row| Tag::parse(row).ok())
            .collect();
        let mut unsigned = EventBuilder::new(Kind::Custom(kind), content.clone())
            .tags(parsed_tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize_unsigned(sender_pk);
        unsigned.ensure_id();
        let id = unsigned
            .id
            .ok_or_else(|| "failed to compute inner MarmotAppEvent id".to_string())?
            .to_hex();
        Ok(Self {
            id,
            pubkey: sender_pk.to_hex(),
            created_at,
            kind,
            tags,
            content,
        })
    }

    /// Recompute the NIP-01 canonical SHA-256 event ID and verify it matches `self.id`.
    pub fn verify_id(&self) -> Result<(), String> {
        let pk = PublicKey::parse(&self.pubkey)
            .map_err(|e| format!("invalid inner app event pubkey: {e}"))?;
        if self.pubkey != pk.to_hex() {
            return Err("inner app event pubkey must be 64-char lowercase hex".into());
        }
        let parsed_tags: Tags = self
            .tags
            .iter()
            .map(Tag::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("invalid inner app event tag: {e}"))?
            .into_iter()
            .collect();
        let computed = EventId::compute(
            &pk,
            &Timestamp::from(self.created_at),
            &Kind::Custom(self.kind),
            &parsed_tags,
            &self.content,
        )
        .to_hex();
        if self.id != computed {
            return Err(format!(
                "inner app event id mismatch: claimed {}, computed {}",
                self.id, computed
            ));
        }
        Ok(())
    }
}

/// Public summary of a joined or created Marmot MLS group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupSummary {
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    pub name: String,
    pub description: String,
    pub admin_pubkeys: Vec<String>,
    pub relays: Vec<String>,
    pub epoch: u64,
    pub members: Vec<String>,
    #[serde(default)]
    pub lifecycle: GroupLifecycle,
    #[serde(default)]
    pub encrypted_media_v2: bool,
}

/// Output of staging a peer addition to an MLS group: publish `commit_event_445`
/// to group relays first, confirm relay `OK`, call [`MarmotEngine::commit_pending`],
/// and NIP-59 gift-wrap `welcome_rumor_444` to the peer's kind-10050 inbox relays.
#[derive(Clone, Debug)]
pub struct AddMemberBundle {
    pub commit_event_445: Event,
    pub welcome_rumor_444: UnsignedEvent,
    pub invited_pubkey_hex: String,
    pub new_epoch: u64,
}

/// Decrypted application event inside a Marmot MLS group (`kind 9`, `7`, `5`, `1009`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecryptedMarmotMessage {
    /// Canonical inner rumor ID (falls back to outer event ID for legacy records).
    pub event_id: String,
    /// Outer kind-445 event ID (for dedup / relay correlation).
    #[serde(default)]
    pub outer_event_id: String,
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    pub sender_pubkey_hex: String,
    #[serde(default = "default_inner_kind")]
    pub kind: u16,
    #[serde(default)]
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub created_at: u64,
    pub epoch: u64,
}

fn default_inner_kind() -> u16 {
    KIND_INNER_CHAT_RUMOR
}

/// Outcome of processing an incoming kind-445 Marmot group event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarmotProcessedEvent {
    ApplicationMessage(DecryptedMarmotMessage),
    EpochAdvanced {
        mls_group_id_hex: String,
        new_epoch: u64,
        members: Vec<String>,
    },
    ProposalQueued {
        mls_group_id_hex: String,
    },
    Ignored,
}

/// Serializable persisted snapshot of a [`MarmotEngine`] instance (intended to be
/// stored inside account-scoped encrypted storage).
#[derive(Serialize, Deserialize)]
struct MarmotEngineSnapshot {
    version: u8,
    identity_pubkey_hex: String,
    signature_keypair_json: String,
    storage_entries: HashMap<String, String>,
    group_index: HashMap<String, MarmotGroupData>,
    #[serde(default)]
    account_identity_proof_v2_b64: Option<String>,
    /// Retained `(epoch, base64(32B exporter key))` per `mls_group_id_hex` for
    /// delayed/reordered `kind 445` group events.
    #[serde(default)]
    retained_group_event_keys: HashMap<String, Vec<(u64, String)>>,
    /// Retained `(epoch, base64(32B media exporter secret))` per `mls_group_id_hex`
    /// for decrypting older `encrypted-media-v2` attachments.
    #[serde(default)]
    retained_media_keys: HashMap<String, Vec<(u64, String)>>,
}

/// Validate the exact kind-445 tag shape and return the 64-char lowercase hex
/// Nostr routing group ID (`h` tag).
///
/// Per the Marmot Nostr transport spec, kind-445 events may contain ONLY:
/// - exactly one `["h", <64 lowercase hex chars>]` tag
/// - at most one `["expiration", <u64>]` tag
///
/// Any extra tag or malformed value is rejected before decryption.
pub fn validate_kind_445_tags(event: &Event) -> Result<String, String> {
    if event.kind.as_u16() != KIND_GROUP_MESSAGE {
        return Err(format!(
            "expected kind {KIND_GROUP_MESSAGE}, got {}",
            event.kind.as_u16()
        ));
    }

    let mut group_id_hex: Option<String> = None;
    let mut saw_expiration = false;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            return Err("kind-445 tag must not be empty".to_string());
        };
        match name {
            "h" => {
                if group_id_hex.is_some() {
                    return Err("kind-445 event must contain exactly one h tag".to_string());
                }
                if slice.len() != 2 {
                    return Err("kind-445 h tag must have exactly 2 elements".to_string());
                }
                let val = &slice[1];
                if val.len() != 64
                    || !val
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err("kind-445 h tag must be 32 bytes of lowercase hex".to_string());
                }
                group_id_hex = Some(val.clone());
            }
            "expiration" => {
                if saw_expiration {
                    return Err(
                        "kind-445 event must contain at most one expiration tag".to_string()
                    );
                }
                if slice.len() != 2 || slice[1].parse::<u64>().is_err() {
                    return Err(
                        "kind-445 expiration tag must be an unsigned Unix timestamp".to_string()
                    );
                }
                saw_expiration = true;
            }
            other => {
                return Err(format!(
                    "kind-445 event contains disallowed tag `{other}`"
                ));
            }
        }
    }

    group_id_hex.ok_or_else(|| "kind-445 event is missing required h tag".to_string())
}

/// Validate a kind-`444` Welcome rumor's tags per the Marmot inbox spec:
/// - Must have kind `444`.
/// - Strict mutual exclusion: MUST NOT carry both `e` and `i` tags.
pub fn validate_kind_444_welcome_tags(rumor: &UnsignedEvent) -> Result<(), String> {
    if rumor.kind.as_u16() != KIND_WELCOME_RUMOR {
        return Err(format!(
            "expected Welcome rumor kind {KIND_WELCOME_RUMOR}, got {}",
            rumor.kind.as_u16()
        ));
    }
    let has_e = rumor
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some("e"));
    let has_i = rumor
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some("i"));
    if has_e && has_i {
        return Err("Welcome rumor cannot contain both `e` and `i` tags".to_string());
    }
    Ok(())
}

/// Pair of `(epoch, 32-byte zeroizing exporter secret)` for media encryption/decryption.
pub type EpochSecretEntry = (u64, Zeroizing<[u8; 32]>);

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
    /// Retained past-epoch `"group-event"` 32-byte exporter keys per group.
    retained_group_event_keys: HashMap<String, Vec<(u64, [u8; 32])>>,
    /// Retained past-epoch `"encrypted-media"` 32-byte exporter secrets per group.
    retained_media_keys: HashMap<String, Vec<(u64, [u8; 32])>>,
}

impl MarmotEngine {
    /// Initialize a fresh MLS identity bound to a 32-byte lowercase hex Nostr pubkey.
    pub fn new(identity_pubkey_hex: impl Into<String>) -> Result<Self, String> {
        let identity_pubkey_hex = identity_pubkey_hex.into().to_ascii_lowercase();
        let pk = PublicKey::parse(&identity_pubkey_hex)
            .map_err(|e| format!("invalid Nostr identity pubkey: {e}"))?;
        let identity_pubkey_bytes = pk.to_bytes();

        let provider = OpenMlsRustCrypto::default();
        let signer = SignatureKeyPair::new(DEFAULT_CIPHERSUITE.signature_algorithm())
            .map_err(|e| format!("generate MLS signature keypair: {e:?}"))?;
        signer
            .store(provider.storage())
            .map_err(|e| format!("store MLS signature keypair: {e:?}"))?;

        // Current Marmot profile: BasicCredential.identity is the raw 32-byte x-only pubkey.
        let credential = BasicCredential::new(identity_pubkey_bytes.to_vec());
        let credential_with_key = CredentialWithKey {
            credential: credential.into(),
            signature_key: signer.to_public_vec().into(),
        };

        Ok(Self {
            identity_pubkey_hex,
            identity_pubkey_bytes,
            provider,
            signer,
            credential_with_key,
            account_identity_proof_v2: None,
            group_index: HashMap::new(),
            retained_group_event_keys: HashMap::new(),
            retained_media_keys: HashMap::new(),
        })
    }

    /// Nostr identity pubkey (64-char lowercase hex) bound to this engine.
    pub fn identity_pubkey_hex(&self) -> &str {
        &self.identity_pubkey_hex
    }

    /// Raw Ed25519 MLS leaf signature public key bytes.
    pub fn mls_signature_public_key(&self) -> Vec<u8> {
        self.signer.to_public_vec()
    }

    /// Whether this engine holds a verified 104-byte `0x8009` AccountIdentityProofV2.
    pub fn has_account_identity_proof(&self) -> bool {
        self.account_identity_proof_v2.is_some()
    }

    /// Build the unsigned unpublished `kind 450` proof event for the account signer.
    pub fn account_identity_proof_request(&self, now_secs: u64) -> Result<UnsignedEvent, String> {
        let pk = PublicKey::from_slice(&self.identity_pubkey_bytes)
            .map_err(|e| format!("invalid identity pubkey: {e}"))?;
        build_account_identity_proof_event(pk, &self.signer.to_public_vec(), now_secs)
    }

    /// Verify and store a signed `kind 450` AccountIdentityProofV2 on this engine.
    pub fn set_signed_account_identity_proof(&mut self, signed_event: &Event) -> Result<(), String> {
        if signed_event.pubkey.to_bytes() != self.identity_pubkey_bytes {
            return Err("signed kind-450 proof pubkey does not match engine identity".into());
        }
        let encoded = encode_account_identity_proof_v2(signed_event, &self.signer.to_public_vec())?;
        self.account_identity_proof_v2 = Some(encoded);
        Ok(())
    }

    /// Serialize complete MLS keystore, signature keypair, proof, retained keys,
    /// and group index to JSON for encrypted persistence.
    pub fn export_snapshot(&self) -> Result<String, String> {
        let sig_json = serde_json::to_string(&self.signer)
            .map_err(|e| format!("serialize MLS signer: {e}"))?;
        let values = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| "MLS storage lock poisoned".to_string())?;
        let mut storage_entries = HashMap::with_capacity(values.len());
        for (k, v) in values.iter() {
            storage_entries.insert(BASE64_STANDARD.encode(k), BASE64_STANDARD.encode(v));
        }
        let encode_key_map = |m: &HashMap<String, Vec<(u64, [u8; 32])>>| {
            m.iter()
                .map(|(gid, list)| {
                    let enc = list
                        .iter()
                        .map(|(ep, key)| (*ep, BASE64_STANDARD.encode(key)))
                        .collect();
                    (gid.clone(), enc)
                })
                .collect()
        };
        let snapshot = MarmotEngineSnapshot {
            version: 2,
            identity_pubkey_hex: self.identity_pubkey_hex.clone(),
            signature_keypair_json: sig_json,
            storage_entries,
            group_index: self.group_index.clone(),
            account_identity_proof_v2_b64: self
                .account_identity_proof_v2
                .as_ref()
                .map(|b| BASE64_STANDARD.encode(b)),
            retained_group_event_keys: encode_key_map(&self.retained_group_event_keys),
            retained_media_keys: encode_key_map(&self.retained_media_keys),
        };
        serde_json::to_string(&snapshot).map_err(|e| format!("serialize MLS snapshot: {e}"))
    }

    /// Restore an engine from a JSON snapshot created by [`Self::export_snapshot`].
    pub fn import_snapshot(json: &str) -> Result<Self, String> {
        let snapshot: MarmotEngineSnapshot =
            serde_json::from_str(json).map_err(|e| format!("parse MLS snapshot: {e}"))?;
        if snapshot.version != 1 && snapshot.version != 2 {
            return Err(format!("unsupported MLS snapshot version {}", snapshot.version));
        }
        let pk = PublicKey::parse(&snapshot.identity_pubkey_hex)
            .map_err(|e| format!("invalid identity pubkey in snapshot: {e}"))?;
        let identity_pubkey_bytes = pk.to_bytes();

        let provider = OpenMlsRustCrypto::default();
        {
            let mut values = provider
                .storage()
                .values
                .write()
                .map_err(|_| "MLS storage lock poisoned".to_string())?;
            for (k_b64, v_b64) in snapshot.storage_entries {
                let k = BASE64_STANDARD
                    .decode(k_b64)
                    .map_err(|e| format!("decode storage key: {e}"))?;
                let v = BASE64_STANDARD
                    .decode(v_b64)
                    .map_err(|e| format!("decode storage value: {e}"))?;
                values.insert(k, v);
            }
        }

        let signer: SignatureKeyPair = serde_json::from_str(&snapshot.signature_keypair_json)
            .map_err(|e| format!("deserialize MLS signer: {e}"))?;
        let credential = BasicCredential::new(identity_pubkey_bytes.to_vec());
        let credential_with_key = CredentialWithKey {
            credential: credential.into(),
            signature_key: signer.to_public_vec().into(),
        };

        let account_identity_proof_v2 = match snapshot.account_identity_proof_v2_b64 {
            Some(b64) => {
                let raw = BASE64_STANDARD
                    .decode(b64)
                    .map_err(|e| format!("decode snapshot account proof: {e}"))?;
                // Drop stale proof if it doesn't verify for this leaf key.
                if verify_account_identity_proof_v2(
                    &raw,
                    &identity_pubkey_bytes,
                    &signer.to_public_vec(),
                )
                .is_ok()
                {
                    Some(raw)
                } else {
                    None
                }
            }
            None => None,
        };

        let decode_key_map = |m: HashMap<String, Vec<(u64, String)>>| {
            let mut out = HashMap::new();
            for (gid, list) in m {
                let mut decoded = Vec::new();
                for (ep, b64) in list {
                    if let Ok(raw) = BASE64_STANDARD.decode(b64)
                        && raw.len() == 32 {
                            let mut arr = [0u8; 32];
                            arr.copy_from_slice(&raw);
                            decoded.push((ep, arr));
                        }
                }
                if !decoded.is_empty() {
                    out.insert(gid, decoded);
                }
            }
            out
        };

        Ok(Self {
            identity_pubkey_hex: pk.to_hex(),
            identity_pubkey_bytes,
            provider,
            signer,
            credential_with_key,
            account_identity_proof_v2,
            group_index: snapshot.group_index,
            retained_group_event_keys: decode_key_map(snapshot.retained_group_event_keys),
            retained_media_keys: decode_key_map(snapshot.retained_media_keys),
        })
    }

    fn marmot_capabilities() -> Capabilities {
        // RFC 9420 §7.2: advertise ONLY non-default extensions & proposals.
        Capabilities::new(
            None,
            Some(&[DEFAULT_CIPHERSUITE]),
            Some(&[ExtensionType::AppDataDictionary]),
            Some(&[ProposalType::AppDataUpdate, ProposalType::SelfRemove]),
            Some(&[CredentialType::Basic]),
        )
    }

    fn leaf_node_extensions(&self) -> Result<Extensions<openmls::treesync::LeafNode>, String> {
        let proof = self.account_identity_proof_v2.as_ref().ok_or_else(|| {
            "account identity proof (0x8009) must be signed before building MLS leaf nodes"
                .to_string()
        })?;
        let supported: BTreeSet<u16> = SUPPORTED_PRIVATE_APP_COMPONENTS.iter().copied().collect();
        let mut dict = AppDataDictionary::new();
        dict.insert(COMP_APP_COMPONENTS, encode_components_list(&supported));
        dict.insert(COMP_ACCOUNT_IDENTITY_PROOF_V2, proof.clone());
        Extensions::single(Extension::AppDataDictionary(
            AppDataDictionaryExtension::new(dict),
        ))
        .map_err(|e| format!("build leaf AppDataDictionary extension: {e:?}"))
    }

    /// Create a fresh current-profile MLS `KeyPackage` and return the unsigned
    /// Nostr **kind `30443`** `EventBuilder` plus its `KeyPackageRef` hex (`i` tag).
    pub fn create_key_package_event(
        &self,
        slot_id: &str,
        now_secs: u64,
    ) -> Result<(EventBuilder, String), String> {
        let leaf_exts = self.leaf_node_extensions()?;
        let kp_bundle = KeyPackage::builder()
            .leaf_node_capabilities(Self::marmot_capabilities())
            .leaf_node_extensions(leaf_exts)
            .mark_as_last_resort()
            .build(
                DEFAULT_CIPHERSUITE,
                &self.provider,
                &self.signer,
                self.credential_with_key.clone(),
            )
            .map_err(|e| format!("build MLS KeyPackage: {e:?}"))?;

        let kp = kp_bundle.key_package();
        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash KeyPackageRef: {e:?}"))?;
        let kp_ref_hex = hex::encode(kp_ref.as_slice());

        let mls_msg = MlsMessageOut::from(kp.clone());
        let bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize KeyPackage: {e}"))?;
        let content = BASE64_STANDARD.encode(&bytes);

        let app_component_tags: Vec<String> = SUPPORTED_PRIVATE_APP_COMPONENTS
            .iter()
            .map(|id| format!("0x{id:04x}"))
            .collect();

        // Current-profile kind-30443 tags (no `encoding` or `relays` tags).
        let tags = vec![
            Tag::custom("d", [slot_id.to_string()]),
            Tag::custom("mls_protocol_version", ["1.0".to_string()]),
            Tag::custom("i", [kp_ref_hex.clone()]),
            Tag::custom("mls_ciphersuite", [format!("0x{:04x}", u16::from(DEFAULT_CIPHERSUITE))]),
            Tag::custom("mls_extensions", ["0x0006".to_string()]),
            Tag::custom("mls_proposals", ["0x0008".to_string(), "0x000a".to_string()]),
            Tag::custom("app_components", app_component_tags),
            Tag::custom("client", ["nostr.blue".to_string()]),
        ];

        let builder = EventBuilder::new(Kind::Custom(KIND_KEY_PACKAGE), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(now_secs));

        Ok((builder, kp_ref_hex))
    }

    /// Parse and cryptographically verify a peer's kind `30443` (or legacy `443`)
    /// KeyPackage event. Verifies:
    /// 1. Nostr Schnorr event signature.
    /// 2. MLS KeyPackage signature & protocol version.
    /// 3. MLS `BasicCredential` matches `event.pubkey` (raw 32-byte pubkey).
    /// 4. Mandatory `0x8009` AccountIdentityProofV2 (when present or required by kind `30443`).
    pub fn parse_and_validate_key_package(
        &self,
        event: &Event,
    ) -> Result<(KeyPackage, String), String> {
        let kind = event.kind.as_u16();
        if kind != KIND_KEY_PACKAGE && kind != KIND_LEGACY_KEY_PACKAGE {
            return Err(format!(
                "expected KeyPackage kind {KIND_KEY_PACKAGE} or {KIND_LEGACY_KEY_PACKAGE}, got {kind}"
            ));
        }
        event
            .verify()
            .map_err(|e| format!("KeyPackage Nostr signature invalid: {e}"))?;

        let raw_bytes = decode_key_package_content(event)?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(&raw_bytes)
            .map_err(|e| format!("deserialize MLS KeyPackage message: {e}"))?;
        let kp_in = match mls_in.extract() {
            MlsMessageBodyIn::KeyPackage(kp) => kp,
            _ => return Err("MLS message is not a KeyPackage".to_string()),
        };

        let kp = kp_in
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|e| format!("validate MLS KeyPackage: {e:?}"))?;

        let author_hex = event.pubkey.to_hex();
        let cred_identity = extract_basic_credential_identity(kp.leaf_node().credential())?;
        if !cred_identity.eq_ignore_ascii_case(&author_hex) {
            return Err(format!(
                "KeyPackage MLS credential `{cred_identity}` does not match event pubkey `{author_hex}`"
            ));
        }

        // Verify account identity proof in LeafNode (0x8009 for current kind-30443;
        // 0x8009 or 0xF2F1 for legacy kind-443; reject hybrid or carrier-free leaves).
        let expected_profile = if kind == KIND_KEY_PACKAGE {
            GroupProtocolProfile::Current
        } else if kp
            .leaf_node()
            .extensions()
            .unknown(LEGACY_ACCOUNT_IDENTITY_PROOF_EXT_TYPE)
            .is_some()
        {
            GroupProtocolProfile::Legacy
        } else {
            GroupProtocolProfile::Current
        };
        verify_leaf_account_identity_proof(kp.leaf_node(), expected_profile)?;

        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash peer KeyPackageRef: {e:?}"))?;
        Ok((kp, hex::encode(kp_ref.as_slice())))
    }

    /// Create a new current-profile Marmot MLS group with the local identity as
    /// founding admin (`AppDataDictionary` `0x0006` + `RequiredCapabilities` +
    /// `PURE_PLAINTEXT_WIRE_FORMAT_POLICY`).
    pub fn create_group(
        &mut self,
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
    ) -> Result<MarmotGroupSummary, String> {
        let canonical_relays = canonicalize_routing_relays(&relays)?;

        let mut nostr_group_id = [0u8; 32];
        let rand_bytes = self
            .provider
            .rand()
            .random_vec(32)
            .map_err(|e| format!("generate nostr_group_id: {e:?}"))?;
        nostr_group_id.copy_from_slice(&rand_bytes);

        let mut admin_bytes: Vec<[u8; 32]> = vec![self.identity_pubkey_bytes];
        for admin in extra_admins {
            if let Ok(pk) = PublicKey::parse(admin.trim()) {
                let bytes = pk.to_bytes();
                if !admin_bytes.contains(&bytes) {
                    admin_bytes.push(bytes);
                }
            }
        }
        admin_bytes.sort();
        admin_bytes.dedup();
        let admin_pubkeys: Vec<String> = admin_bytes.iter().map(hex::encode).collect();

        let required_components: BTreeSet<u16> =
            REQUIRED_GROUP_APP_COMPONENTS.iter().copied().collect();
        let mut dict = AppDataDictionary::new();
        dict.insert(
            COMP_APP_COMPONENTS,
            encode_components_list(&required_components),
        );
        dict.insert(
            COMP_GROUP_PROFILE,
            encode_group_profile_v1(&name, &description)?,
        );
        dict.insert(COMP_GROUP_ADMIN_POLICY, encode_admin_policy_v1(&admin_bytes)?);
        dict.insert(
            COMP_NOSTR_ROUTING,
            encode_nostr_routing_v1(nostr_group_id, &canonical_relays)?,
        );
        dict.insert(
            COMP_GROUP_LIFECYCLE,
            encode_group_lifecycle_v1(GroupLifecycle::Active),
        );

        let req_caps = RequiredCapabilitiesExtension::new(
            &[ExtensionType::AppDataDictionary],
            &[ProposalType::AppDataUpdate, ProposalType::SelfRemove],
            &[CredentialType::Basic],
        );
        let gc_extensions = Extensions::from_vec(vec![
            Extension::RequiredCapabilities(req_caps),
            Extension::AppDataDictionary(AppDataDictionaryExtension::new(dict)),
        ])
        .map_err(|e| format!("build GroupContext extensions: {e:?}"))?;

        let leaf_exts = self.leaf_node_extensions()?;
        let create_config = MlsGroupCreateConfig::builder()
            .ciphersuite(DEFAULT_CIPHERSUITE)
            .capabilities(Self::marmot_capabilities())
            .with_leaf_node_extensions(leaf_exts)
            .map_err(|e| format!("set leaf extensions on group config: {e:?}"))?
            .wire_format_policy(PURE_PLAINTEXT_WIRE_FORMAT_POLICY)
            .max_past_epochs(DEFAULT_MAX_PAST_EPOCHS)
            .with_group_context_extensions(gc_extensions)
            .use_ratchet_tree_extension(true)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(
                DEFAULT_OUT_OF_ORDER_TOLERANCE,
                DEFAULT_MAX_FORWARD_DISTANCE,
            ))
            .build();

        let group = MlsGroup::new(
            &self.provider,
            &self.signer,
            &create_config,
            self.credential_with_key.clone(),
        )
        .map_err(|e| format!("create MLS group: {e:?}"))?;

        let mls_group_id_hex = hex::encode(group.group_id().as_slice());
        let group_data = MarmotGroupData {
            version: GROUP_DATA_VERSION,
            nostr_group_id,
            name,
            description,
            admin_pubkeys,
            relays: canonical_relays,
            lifecycle: GroupLifecycle::Active,
            encrypted_media_v2: true,
        };
        self.record_epoch_exporters(&mls_group_id_hex, &group);
        self.group_index.insert(mls_group_id_hex.clone(), group_data);
        self.group_summary(&mls_group_id_hex)
    }

    /// Stage adding a peer to an existing MLS group WITHOUT merging the pending
    /// commit locally.
    ///
    /// Callers MUST publish `commit_event_445` to group relays and confirm ≥1
    /// relay `OK` before calling [`Self::commit_pending`]; if publishing fails,
    /// call [`Self::abort_pending_commit`] to keep local state consistent.
    pub fn stage_add_member(
        &mut self,
        mls_group_id_hex: &str,
        peer_kp_event: &Event,
        now_secs: u64,
    ) -> Result<AddMemberBundle, String> {
        let (peer_kp, _kp_ref_hex) = self.parse_and_validate_key_package(peer_kp_event)?;
        let invited_pubkey_hex = peer_kp_event.pubkey.to_hex();

        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        self.ensure_local_is_admin(&group_data)?;
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return Err("cannot add members to a disbanded group".into());
        }

        let mut group = self.load_group(mls_group_id_hex)?;
        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;

        let (commit_out, welcome_out, _group_info) = group
            .add_members(&self.provider, &self.signer, &[peer_kp])
            .map_err(|e| format!("MLS add_members failed: {e:?}"))?;

        let commit_bytes = commit_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS commit: {e}"))?;
        let commit_event_445 = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;

        let welcome_bytes = welcome_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS welcome: {e}"))?;
        let welcome_b64 = BASE64_STANDARD.encode(&welcome_bytes);

        // Strict MIP-02 / inbox_sealer rule: published KP Welcome carries ONLY
        // `["e", kp_event_id]` (NEVER `i` alongside `e`, NEVER `encoding`) plus
        // required `["relays", ...]`.
        let welcome_tags = vec![
            Tag::custom("e", [peer_kp_event.id.to_hex()]),
            Tag::custom("relays", group_data.relays.clone()),
        ];

        let sender_pk = PublicKey::from_slice(&self.identity_pubkey_bytes)
            .map_err(|e| format!("parse local pubkey: {e}"))?;
        let mut welcome_rumor_444 =
            EventBuilder::new(Kind::Custom(KIND_WELCOME_RUMOR), welcome_b64)
                .tags(welcome_tags)
                .custom_created_at(Timestamp::from(now_secs))
                .finalize_unsigned(sender_pk);
        welcome_rumor_444.ensure_id();

        Ok(AddMemberBundle {
            commit_event_445,
            welcome_rumor_444,
            invited_pubkey_hex,
            new_epoch: target_epoch,
        })
    }

    /// Convenience helper (primarily for tests) that stages AND immediately merges
    /// an add-member commit. Production code should use [`Self::stage_add_member`]
    /// + relay publish confirmation + [`Self::commit_pending`].
    pub fn add_member(
        &mut self,
        mls_group_id_hex: &str,
        peer_kp_event: &Event,
        now_secs: u64,
    ) -> Result<AddMemberBundle, String> {
        let bundle = self.stage_add_member(mls_group_id_hex, peer_kp_event, now_secs)?;
        self.commit_pending(mls_group_id_hex)?;
        Ok(bundle)
    }

    /// Merge a previously staged pending commit AFTER relays confirm acceptance.
    pub fn commit_pending(&mut self, mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
        let mut group = self.load_group(mls_group_id_hex)?;
        self.record_epoch_exporters(mls_group_id_hex, &group);
        group
            .merge_pending_commit(&self.provider)
            .map_err(|e| format!("merge pending MLS commit: {e:?}"))?;
        self.record_epoch_exporters(mls_group_id_hex, &group);
        if let Ok(updated) = extract_group_data_from_group(&group) {
            self.group_index.insert(mls_group_id_hex.to_string(), updated);
        }
        self.group_summary(mls_group_id_hex)
    }

    /// Roll back a staged pending commit when relay publishing fails so local
    /// epoch state never diverges from the group.
    pub fn abort_pending_commit(&mut self, mls_group_id_hex: &str) -> Result<(), String> {
        let mut group = self.load_group(mls_group_id_hex)?;
        group
            .clear_pending_commit(self.provider.storage())
            .map_err(|e| format!("clear pending MLS commit: {e:?}"))
    }

    /// Join an MLS group from a NIP-59 unwrapped **kind `444`** Welcome rumor.
    pub fn join_from_welcome(
        &mut self,
        welcome_rumor: &UnsignedEvent,
    ) -> Result<MarmotGroupSummary, String> {
        validate_kind_444_welcome_tags(welcome_rumor)?;

        let welcome_bytes = BASE64_STANDARD
            .decode(welcome_rumor.content.trim())
            .map_err(|e| format!("decode Welcome base64: {e}"))?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(&welcome_bytes)
            .map_err(|e| format!("deserialize MLS Welcome message: {e}"))?;
        let welcome = match mls_in.extract() {
            MlsMessageBodyIn::Welcome(w) => w,
            _ => return Err("MLS message is not a Welcome".to_string()),
        };

        let join_config = MlsGroupJoinConfig::builder()
            .wire_format_policy(PURE_PLAINTEXT_WIRE_FORMAT_POLICY)
            .max_past_epochs(DEFAULT_MAX_PAST_EPOCHS)
            .use_ratchet_tree_extension(true)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(
                DEFAULT_OUT_OF_ORDER_TOLERANCE,
                DEFAULT_MAX_FORWARD_DISTANCE,
            ))
            .build();
        let staged = StagedWelcome::new_from_welcome(&self.provider, &join_config, welcome, None)
            .map_err(|e| format!("stage MLS Welcome: {e:?}"))?;
        let group_profile = classify_group_profile(staged.group_context().extensions())?;
        let welcome_group_data =
            extract_group_data_from_extensions(staged.group_context().extensions())?;
        // Verify the Welcome sender's leaf identity proof, NIP-59 rumor pubkey
        // binding, AND admin authorization BEFORE accepting into local storage.
        let welcome_sender_leaf = staged
            .welcome_sender()
            .map_err(|e| format!("Welcome missing sender leaf: {e:?}"))?;
        verify_leaf_account_identity_proof(welcome_sender_leaf, group_profile)?;
        let welcome_sender_pk = extract_basic_credential_identity(welcome_sender_leaf.credential())?;
        if !welcome_rumor
            .pubkey
            .to_hex()
            .eq_ignore_ascii_case(&welcome_sender_pk)
        {
            return Err(format!(
                "Welcome rumor pubkey `{}` does not match MLS Welcome sender leaf `{welcome_sender_pk}`",
                welcome_rumor.pubkey.to_hex()
            ));
        }
        if !is_admin_pubkey(&welcome_group_data, &welcome_sender_pk) {
            return Err(format!(
                "Welcome sender `{welcome_sender_pk}` is not an authorized group admin"
            ));
        }
        let mut group = staged
            .into_group(&self.provider)
            .map_err(|e| format!("join MLS group from Welcome: {e:?}"))?;
        // Verify every existing member leaf in the ratchet tree carries a valid
        // profile-matched Schnorr binding to its claimed Nostr BasicCredential.
        if let Err(e) = verify_all_ratchet_tree_leaves(&group, group_profile) {
            let _ = group.delete(self.provider.storage());
            return Err(e);
        }

        let group_data = extract_group_data_from_group(&group)?;
        let mls_group_id_hex = hex::encode(group.group_id().as_slice());
        self.record_epoch_exporters(&mls_group_id_hex, &group);
        self.group_index.insert(mls_group_id_hex.clone(), group_data);
        self.group_summary(&mls_group_id_hex)
    }

    /// Stage an MLS SelfUpdate commit (post-compromise security key rotation)
    /// without merging locally until relays confirm `OK`.
    pub fn stage_self_update(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let mut group = self.load_group(mls_group_id_hex)?;
        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;

        let commit_bundle = group
            .self_update(
                &self.provider,
                &self.signer,
                LeafNodeParameters::default(),
            )
            .map_err(|e| format!("MLS self_update failed: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize self_update commit: {e}"))?;
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok((event, target_epoch))
    }

    /// Convenience wrapper that stages and immediately merges `self_update`.
    pub fn self_update(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let (event, epoch) = self.stage_self_update(mls_group_id_hex, now_secs)?;
        self.commit_pending(mls_group_id_hex)?;
        Ok((event, epoch))
    }

    /// Stage removing ALL MLS leaves belonging to `target_pubkey_hex` (admin-only).
    /// Also strips `target_pubkey_hex` from `admin_pubkeys` if present (refusing
    /// to deplete the last remaining admin).
    pub fn stage_remove_member(
        &mut self,
        mls_group_id_hex: &str,
        target_pubkey_hex: &str,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let target_hex = PublicKey::parse(target_pubkey_hex.trim())
            .map_err(|e| format!("invalid member pubkey: {e}"))?
            .to_hex();
        if target_hex == self.identity_pubkey_hex {
            return Err("use leave_group to remove yourself from a group".into());
        }
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        self.ensure_local_is_admin(&group_data)?;

        let mut group = self.load_group(mls_group_id_hex)?;
        let leaf_indices: Vec<LeafNodeIndex> = group
            .members()
            .filter_map(|m| {
                let id = extract_basic_credential_identity(&m.credential).ok()?;
                id.eq_ignore_ascii_case(&target_hex).then_some(m.index)
            })
            .collect();
        if leaf_indices.is_empty() {
            return Err(format!("member {target_hex} is not in this group"));
        }

        let remaining_admins: Vec<[u8; 32]> = group_data
            .admin_pubkeys
            .iter()
            .filter(|a| !a.eq_ignore_ascii_case(&target_hex))
            .filter_map(|a| PublicKey::parse(a).ok().map(|p| p.to_bytes()))
            .collect();
        if remaining_admins.is_empty() {
            return Err("cannot remove the last group admin".into());
        }

        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;

        let mut proposals: Vec<Proposal> = Vec::new();
        let mut app_updates: Vec<(u16, Vec<u8>)> = Vec::new();
        if group_data
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&target_hex))
            && group.extensions().app_data_dictionary().is_some()
        {
            let encoded_admins = encode_admin_policy_v1(&remaining_admins)?;
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_ADMIN_POLICY, encoded_admins.clone()),
            )));
            app_updates.push((COMP_GROUP_ADMIN_POLICY, encoded_admins));
        }

        let mut builder = group
            .commit_builder()
            .propose_removals(leaf_indices)
            .add_proposals(proposals)
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for remove commit: {e:?}"))?;
        if !app_updates.is_empty() {
            let mut updater = builder.app_data_dictionary_updater();
            for (cid, bytes) in app_updates {
                updater.set(ComponentData::from_parts(cid, bytes.into()));
            }
            let changes = updater.changes();
            builder.with_app_data_dictionary_updates(changes);
        }
        let commit_bundle = builder
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                allow_safe_pending_proposal,
            )
            .map_err(|e| format!("build remove commit: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("stage remove commit: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize remove commit: {e}"))?;
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok((event, target_epoch))
    }

    /// Stage an admin `AppDataUpdate` commit updating group name, description,
    /// relays, admin policy, or lifecycle (`Disbanded`).
    #[allow(clippy::too_many_arguments)]
    pub fn stage_update_group_metadata(
        &mut self,
        mls_group_id_hex: &str,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
        admin_pubkeys: Option<Vec<String>>,
        disband: bool,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        self.ensure_local_is_admin(&group_data)?;
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return Err("disbanded groups cannot be modified".into());
        }

        let mut group = self.load_group(mls_group_id_hex)?;
        if group.extensions().app_data_dictionary().is_none() {
            return Err("legacy 0xF2EE groups do not support AppDataUpdate metadata edits".into());
        }

        let mut proposals = Vec::new();
        let mut app_updates: Vec<(u16, Vec<u8>)> = Vec::new();
        if name.is_some() || description.is_some() {
            let new_name = name.unwrap_or_else(|| group_data.name.clone());
            let new_desc = description.unwrap_or_else(|| group_data.description.clone());
            let encoded = encode_group_profile_v1(&new_name, &new_desc)?;
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_PROFILE, encoded.clone()),
            )));
            app_updates.push((COMP_GROUP_PROFILE, encoded));
        }
        if let Some(new_relays) = relays {
            let encoded = encode_nostr_routing_v1(group_data.nostr_group_id, &new_relays)?;
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_NOSTR_ROUTING, encoded.clone()),
            )));
            app_updates.push((COMP_NOSTR_ROUTING, encoded));
        }
        if let Some(new_admins) = admin_pubkeys {
            let mut admin_bytes = Vec::new();
            for a in new_admins {
                let pk = PublicKey::parse(a.trim())
                    .map_err(|e| format!("invalid admin pubkey `{a}`: {e}"))?;
                admin_bytes.push(pk.to_bytes());
            }
            let encoded = encode_admin_policy_v1(&admin_bytes)?;
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_ADMIN_POLICY, encoded.clone()),
            )));
            app_updates.push((COMP_GROUP_ADMIN_POLICY, encoded));
        }
        if disband {
            let encoded = encode_group_lifecycle_v1(GroupLifecycle::Disbanded);
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_LIFECYCLE, encoded.clone()),
            )));
            app_updates.push((COMP_GROUP_LIFECYCLE, encoded));
        }
        if proposals.is_empty() {
            return Err("no group metadata changes requested".into());
        }

        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;
        let mut builder = group
            .commit_builder()
            .add_proposals(proposals)
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for metadata commit: {e:?}"))?;
        let mut updater = builder.app_data_dictionary_updater();
        for (cid, bytes) in app_updates {
            updater.set(ComponentData::from_parts(cid, bytes.into()));
        }
        let changes = updater.changes();
        builder.with_app_data_dictionary_updates(changes);
        let commit_bundle = builder
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                allow_safe_pending_proposal,
            )
            .map_err(|e| format!("build metadata commit: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("stage metadata commit: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize metadata commit: {e}"))?;
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok((event, target_epoch))
    }

    /// Create a `SelfRemove` proposal (`kind 445`) so the local device leaves
    /// the MLS group cleanly. Call [`Self::forget_local_group`] after relay publish.
    pub fn create_self_remove(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<Event, String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let mut group = self.load_group(mls_group_id_hex)?;
        let exporter_key = self.export_group_event_key(&group)?;
        let msg_out = group
            .leave_group_via_self_remove(&self.provider, &self.signer)
            .map_err(|e| format!("MLS SelfRemove failed: {e:?}"))?;
        let bytes = msg_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize SelfRemove proposal: {e}"))?;
        self.seal_kind_445(&group_data.nostr_group_id_hex(), &exporter_key, &bytes, now_secs)
    }

    /// Remove a group from local state (used after leaving or on desync reset).
    pub fn forget_local_group(&mut self, mls_group_id_hex: &str) {
        self.group_index.remove(mls_group_id_hex);
        self.retained_group_event_keys.remove(mls_group_id_hex);
        self.retained_media_keys.remove(mls_group_id_hex);
        if let Ok(mut group) = self.load_group(mls_group_id_hex) {
            let _ = group.delete(self.provider.storage());
        }
    }

    /// Export the current epoch's 32-byte `encrypted-media` exporter secret +
    /// current epoch number (for `encrypted-media-v2` upload pinning).
    pub fn export_media_secret(&self, mls_group_id_hex: &str) -> Result<(u64, Zeroizing<[u8; 32]>), String> {
        let group = self.load_group(mls_group_id_hex)?;
        let epoch = group.epoch().as_u64();
        let secret = self.export_media_secret_for_group(&group)?;
        Ok((epoch, secret))
    }

    /// Return all candidate 32-byte `encrypted-media` exporter secrets (current
    /// epoch first, followed by retained past epochs newest-first) for decrypting
    /// `encrypted-media-v2` attachments across epoch boundaries.
    pub fn candidate_media_secrets(
        &self,
        mls_group_id_hex: &str,
    ) -> Result<Vec<EpochSecretEntry>, String> {
        let group = self.load_group(mls_group_id_hex)?;
        let cur_epoch = group.epoch().as_u64();
        let mut out = vec![(cur_epoch, self.export_media_secret_for_group(&group)?)];
        if let Some(retained) = self.retained_media_keys.get(mls_group_id_hex) {
            for (ep, key) in retained.iter().rev() {
                if *ep != cur_epoch {
                    out.push((*ep, Zeroizing::new(*key)));
                }
            }
        }
        Ok(out)
    }

    /// Return `true` if any joined MLS group currently has an uncommitted
    /// staged pending commit (waiting for relay `OK`). Snapshots must not be
    /// persisted while a pending commit is uncommitted.
    pub fn has_any_pending_commit(&self) -> bool {
        self.group_index.keys().any(|gid| {
            self.load_group(gid)
                .is_ok_and(|g| g.pending_commit().is_some())
        })
    }

    /// Encrypt an inner `MarmotAppEvent` (`kind 9` chat, `7` reaction, `5` delete,
    /// `1009` edit) with arbitrary tags into an ephemeral-signed `kind 445` event,
    /// optionally enforcing that the group's current epoch matches `expected_epoch`.
    ///
    /// Outer kind-445 `created_at` is bound to `now_secs == inner.created_at`.
    pub fn encrypt_group_app_event_at_epoch(
        &mut self,
        mls_group_id_hex: &str,
        inner_kind: u16,
        content: &str,
        tags: Vec<Vec<String>>,
        now_secs: u64,
        expected_epoch: Option<u64>,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return Err("cannot send messages in a disbanded group".into());
        }
        let nostr_group_id_hex = group_data.nostr_group_id_hex();
        let mut group = self.load_group(mls_group_id_hex)?;
        let epoch = group.epoch().as_u64();
        if let Some(expected) = expected_epoch
            && epoch != expected {
                return Err(format!(
                    "Group keys rotated while preparing attachment (expected epoch {expected}, current epoch {epoch}); please retry"
                ));
            }

        let sender_pk = PublicKey::from_slice(&self.identity_pubkey_bytes)
            .map_err(|e| format!("parse sender pubkey: {e}"))?;
        let app_event =
            MarmotAppEvent::build(sender_pk, inner_kind, content.to_string(), tags.clone(), now_secs)?;
        let rumor_json = serde_json::to_string(&app_event)
            .map_err(|e| format!("serialize inner MarmotAppEvent: {e}"))?;

        let mls_msg = group
            .create_message(&self.provider, &self.signer, rumor_json.as_bytes())
            .map_err(|e| format!("MLS create_message failed: {e:?}"))?;
        let mls_bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS application message: {e}"))?;

        let exporter_key = self.export_group_event_key(&group)?;
        let outer_event =
            self.seal_kind_445(&nostr_group_id_hex, &exporter_key, &mls_bytes, now_secs)?;

        let local_copy = DecryptedMarmotMessage {
            event_id: app_event.id,
            outer_event_id: outer_event.id.to_hex(),
            mls_group_id_hex: mls_group_id_hex.to_string(),
            nostr_group_id_hex,
            sender_pubkey_hex: self.identity_pubkey_hex.clone(),
            kind: inner_kind,
            tags,
            content: content.to_string(),
            created_at: now_secs,
            epoch,
        };
        Ok((outer_event, local_copy))
    }

    /// Encrypt an inner `MarmotAppEvent` (`kind 9` chat, `7` reaction, `5` delete,
    /// `1009` edit) with arbitrary tags into an ephemeral-signed `kind 445` event.
    ///
    /// Outer kind-445 `created_at` is bound to `now_secs == inner.created_at`.
    pub fn encrypt_group_app_event(
        &mut self,
        mls_group_id_hex: &str,
        inner_kind: u16,
        content: &str,
        tags: Vec<Vec<String>>,
        now_secs: u64,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        self.encrypt_group_app_event_at_epoch(
            mls_group_id_hex,
            inner_kind,
            content,
            tags,
            now_secs,
            None,
        )
    }

    /// Encrypt a plaintext `kind 9` chat message into an MLS ApplicationMessage
    /// wrapped inside an ephemeral-key-signed **kind `445`** Nostr group event.
    pub fn encrypt_group_message(
        &mut self,
        mls_group_id_hex: &str,
        plaintext: &str,
        now_secs: u64,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        self.encrypt_group_app_event(
            mls_group_id_hex,
            KIND_INNER_CHAT_RUMOR,
            plaintext,
            Vec::new(),
            now_secs,
        )
    }

    /// Verify, peel (checking current + retained past epochs), and process an
    /// incoming **kind `445`** Marmot group event.
    pub fn process_group_event(&mut self, event: &Event) -> Result<MarmotProcessedEvent, String> {
        event
            .verify()
            .map_err(|e| format!("kind-445 signature invalid: {e}"))?;
        let nostr_group_id_hex = validate_kind_445_tags(event)?;

        let mls_group_id_hex = self
            .group_index
            .iter()
            .find(|(_, data)| data.nostr_group_id_hex() == nostr_group_id_hex)
            .map(|(id, _)| id.clone())
            .ok_or_else(|| format!("no joined MLS group for h={nostr_group_id_hex}"))?;

        let mut group = self.load_group(&mls_group_id_hex)?;
        let mls_bytes = self.peel_with_candidate_keys(&mls_group_id_hex, &group, &event.content)?;

        let mls_in = MlsMessageIn::tls_deserialize_exact(&mls_bytes)
            .map_err(|e| format!("deserialize MLS message inside kind-445: {e}"))?;
        let protocol_msg: ProtocolMessage = mls_in
            .try_into_protocol_message()
            .map_err(|e| format!("expected MLS ProtocolMessage: {e:?}"))?;

        let processed = group
            .process_message(&self.provider, protocol_msg)
            .map_err(|e| format!("MLS process_message failed: {e:?}"))?;

        let sender_identity = extract_basic_credential_identity(processed.credential())?;
        let msg_epoch = processed.epoch().as_u64();
        let current_group_data = self
            .group_index
            .get(&mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;

        match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(app_msg) => {
                // Disbanded is terminal: reject new messages at or beyond the
                // disbanded epoch (delayed messages from strictly earlier epochs
                // are still readable via retained exporters).
                if current_group_data.lifecycle == GroupLifecycle::Disbanded
                    && msg_epoch >= group.epoch().as_u64()
                {
                    return Err("rejecting application message in permanently disbanded MLS group".into());
                }
                let raw_bytes = app_msg.into_bytes();
                let app_event: MarmotAppEvent = serde_json::from_slice(&raw_bytes)
                    .map_err(|e| format!("parse inner MarmotAppEvent JSON: {e}"))?;
                app_event.verify_id()?;
                if !app_event.pubkey.eq_ignore_ascii_case(&sender_identity) {
                    return Err(format!(
                        "inner app event pubkey `{}` does not match authenticated MLS sender `{sender_identity}`",
                        app_event.pubkey
                    ));
                }
                // Peer-sent kind-1210 system events are ignored over the wire
                // (system rows are strictly locally derived).
                if app_event.kind == KIND_INNER_SYSTEM {
                    return Ok(MarmotProcessedEvent::Ignored);
                }
                Ok(MarmotProcessedEvent::ApplicationMessage(
                    DecryptedMarmotMessage {
                        event_id: app_event.id,
                        outer_event_id: event.id.to_hex(),
                        mls_group_id_hex,
                        nostr_group_id_hex,
                        sender_pubkey_hex: sender_identity,
                        kind: app_event.kind,
                        tags: app_event.tags,
                        content: app_event.content,
                        created_at: app_event.created_at,
                        epoch: msg_epoch,
                    },
                ))
            }
            ProcessedMessageContent::StagedCommitMessage(staged_commit) => {
                let validated_group_data = validate_staged_commit(
                    &group,
                    &current_group_data,
                    &sender_identity,
                    &staged_commit,
                )?;
                let self_removed = staged_commit.self_removed();
                self.record_epoch_exporters(&mls_group_id_hex, &group);
                group
                    .merge_staged_commit(&self.provider, *staged_commit)
                    .map_err(|e| format!("merge staged MLS commit: {e:?}"))?;
                let new_epoch = group.epoch().as_u64();
                let members = collect_group_members(&group);
                if self_removed || !group.is_active() {
                    self.forget_local_group(&mls_group_id_hex);
                } else {
                    self.record_epoch_exporters(&mls_group_id_hex, &group);
                    self.group_index
                        .insert(mls_group_id_hex.clone(), validated_group_data);
                }
                Ok(MarmotProcessedEvent::EpochAdvanced {
                    mls_group_id_hex,
                    new_epoch,
                    members,
                })
            }
            ProcessedMessageContent::ProposalMessage(proposal) => {
                if current_group_data.lifecycle == GroupLifecycle::Disbanded {
                    return Err("rejecting MLS proposal in permanently disbanded group".into());
                }
                let group_profile = classify_group_profile(group.extensions())?;
                validate_proposal_authorization(
                    &group,
                    &current_group_data,
                    group_profile,
                    proposal.proposal(),
                    proposal.sender(),
                    None,
                )?;
                group
                    .store_pending_proposal(self.provider.storage(), *proposal)
                    .map_err(|e| format!("store pending MLS proposal: {e:?}"))?;
                Ok(MarmotProcessedEvent::ProposalQueued { mls_group_id_hex })
            }
            ProcessedMessageContent::UnresolvedAppDataCommit(unresolved) => {
                if current_group_data.lifecycle == GroupLifecycle::Disbanded {
                    return Err(
                        "rejecting AppDataUpdate commit in permanently disbanded MLS group".into(),
                    );
                }
                if !is_admin_pubkey(&current_group_data, &sender_identity) {
                    return Err(format!(
                        "rejecting AppDataUpdate commit from non-admin `{sender_identity}`"
                    ));
                }
                let mut updater = group.app_data_dictionary_updater();
                for prop in unresolved.app_data_update_proposals() {
                    let cid = prop.component_id();
                    match prop.operation() {
                        AppDataUpdateOperation::Update(data) => {
                            updater.set(ComponentData::from_parts(cid, data.clone()));
                        }
                        AppDataUpdateOperation::Remove => {
                            if is_mandatory_group_component(cid) {
                                return Err(format!(
                                    "rejecting AppDataUpdate commit removing mandatory component 0x{cid:04x}"
                                ));
                            }
                            updater.remove(&cid);
                        }
                    }
                }
                let changes = updater.changes();
                let staged_commit = group
                    .stage_app_data_commit(&self.provider, *unresolved, changes)
                    .map_err(|e| format!("stage resolved AppDataUpdate commit: {e:?}"))?;
                let validated_group_data = validate_staged_commit(
                    &group,
                    &current_group_data,
                    &sender_identity,
                    &staged_commit,
                )?;
                let self_removed = staged_commit.self_removed();
                self.record_epoch_exporters(&mls_group_id_hex, &group);
                group
                    .merge_staged_commit(&self.provider, staged_commit)
                    .map_err(|e| format!("merge resolved AppDataUpdate commit: {e:?}"))?;
                let new_epoch = group.epoch().as_u64();
                let members = collect_group_members(&group);
                if self_removed || !group.is_active() {
                    self.forget_local_group(&mls_group_id_hex);
                } else {
                    self.record_epoch_exporters(&mls_group_id_hex, &group);
                    self.group_index
                        .insert(mls_group_id_hex.clone(), validated_group_data);
                }
                Ok(MarmotProcessedEvent::EpochAdvanced {
                    mls_group_id_hex,
                    new_epoch,
                    members,
                })
            }
            ProcessedMessageContent::ExternalJoinProposalMessage(_)
            | ProcessedMessageContent::OwnPendingCommit
            | ProcessedMessageContent::OwnPrivateMessage => Ok(MarmotProcessedEvent::Ignored),
        }
    }

    /// List summaries of all active groups known to this engine.
    pub fn list_groups(&self) -> Vec<MarmotGroupSummary> {
        let mut out = Vec::with_capacity(self.group_index.len());
        for mls_group_id_hex in self.group_index.keys() {
            if let Ok(summary) = self.group_summary(mls_group_id_hex) {
                out.push(summary);
            }
        }
        out.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then(a.mls_group_id_hex.cmp(&b.mls_group_id_hex))
        });
        out
    }

    /// Return the summary of one group by its MLS group ID hex.
    pub fn group_summary(&self, mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
        let data = self
            .group_index
            .get(mls_group_id_hex)
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let group = self.load_group(mls_group_id_hex)?;
        Ok(MarmotGroupSummary {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            nostr_group_id_hex: data.nostr_group_id_hex(),
            name: data.name.clone(),
            description: data.description.clone(),
            admin_pubkeys: data.admin_pubkeys.clone(),
            relays: data.relays.clone(),
            epoch: group.epoch().as_u64(),
            members: collect_group_members(&group),
            lifecycle: data.lifecycle,
            encrypted_media_v2: data.encrypted_media_v2,
        })
    }

    fn ensure_local_is_admin(&self, data: &MarmotGroupData) -> Result<(), String> {
        if data
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&self.identity_pubkey_hex))
        {
            Ok(())
        } else {
            Err("only group admins can perform this action".into())
        }
    }

    fn load_group(&self, mls_group_id_hex: &str) -> Result<MlsGroup, String> {
        let bytes =
            hex::decode(mls_group_id_hex).map_err(|e| format!("invalid mls_group_id hex: {e}"))?;
        let gid = GroupId::from_slice(&bytes);
        MlsGroup::load(self.provider.storage(), &gid)
            .map_err(|e| format!("load MLS group: {e:?}"))?
            .ok_or_else(|| format!("MLS group {mls_group_id_hex} not found in keystore"))
    }

    fn export_group_event_key(&self, group: &MlsGroup) -> Result<Zeroizing<[u8; 32]>, String> {
        let exported = group
            .export_secret(self.provider.crypto(), EXPORTER_LABEL, EXPORTER_CONTEXT, 32)
            .map_err(|e| format!("MLS export_secret(group-event) failed: {e:?}"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(exported.as_slice());
        Ok(key)
    }

    fn export_media_secret_for_group(&self, group: &MlsGroup) -> Result<Zeroizing<[u8; 32]>, String> {
        let exported = group
            .export_secret(
                self.provider.crypto(),
                EXPORTER_LABEL,
                EXPORTER_MEDIA_CONTEXT,
                32,
            )
            .map_err(|e| format!("MLS export_secret(encrypted-media) failed: {e:?}"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(exported.as_slice());
        Ok(key)
    }

    fn record_epoch_exporters(&mut self, mls_group_id_hex: &str, group: &MlsGroup) {
        let epoch = group.epoch().as_u64();
        if let Ok(key) = self.export_group_event_key(group) {
            let entry = self
                .retained_group_event_keys
                .entry(mls_group_id_hex.to_string())
                .or_default();
            if !entry.iter().any(|(ep, _)| *ep == epoch) {
                entry.push((epoch, *key));
                if entry.len() > MAX_RETAINED_EXPORTER_EPOCHS {
                    let excess = entry.len() - MAX_RETAINED_EXPORTER_EPOCHS;
                    entry.drain(0..excess);
                }
            }
        }
        if let Ok(mkey) = self.export_media_secret_for_group(group) {
            let entry = self
                .retained_media_keys
                .entry(mls_group_id_hex.to_string())
                .or_default();
            if !entry.iter().any(|(ep, _)| *ep == epoch) {
                entry.push((epoch, *mkey));
                if entry.len() > MAX_RETAINED_EXPORTER_EPOCHS {
                    let excess = entry.len() - MAX_RETAINED_EXPORTER_EPOCHS;
                    entry.drain(0..excess);
                }
            }
        }
    }

    fn peel_with_candidate_keys(
        &self,
        mls_group_id_hex: &str,
        group: &MlsGroup,
        content: &str,
    ) -> Result<Vec<u8>, String> {
        let current_key = self.export_group_event_key(group)?;
        if let Ok(plain) = peel_kind_445_content(content, &current_key) {
            return Ok(plain);
        }
        if let Some(retained) = self.retained_group_event_keys.get(mls_group_id_hex) {
            for (_ep, past_key) in retained.iter().rev() {
                if past_key == &*current_key {
                    continue;
                }
                if let Ok(plain) = peel_kind_445_content(content, past_key) {
                    return Ok(plain);
                }
            }
        }
        Err("kind-445 outer ChaCha20Poly1305 decryption failed (wrong epoch or tampered)".into())
    }

    fn seal_kind_445(
        &self,
        nostr_group_id_hex: &str,
        exporter_key: &[u8; 32],
        mls_bytes: &[u8],
        now_secs: u64,
    ) -> Result<Event, String> {
        let rand_nonce = self
            .provider
            .rand()
            .random_vec(NONCE_LEN)
            .map_err(|e| format!("generate kind-445 nonce: {e:?}"))?;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&rand_nonce);

        let cipher = ChaCha20Poly1305::new_from_slice(exporter_key)
            .map_err(|e| format!("init ChaCha20Poly1305: {e}"))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: mls_bytes,
                    aad: b"",
                },
            )
            .map_err(|_| "ChaCha20Poly1305 encrypt failed".to_string())?;

        let mut framed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        framed.extend_from_slice(&nonce);
        framed.extend_from_slice(&ciphertext);
        let content = BASE64_STANDARD.encode(&framed);

        // Fresh ephemeral Nostr key per kind-445 event (never the account identity).
        let ephemeral = Keys::generate();
        EventBuilder::new(Kind::Custom(KIND_GROUP_MESSAGE), content)
            .tag(Tag::custom("h", [nostr_group_id_hex.to_string()]))
            .custom_created_at(Timestamp::from(now_secs))
            .finalize(&ephemeral)
            .map_err(|e| format!("sign ephemeral kind-445 event: {e}"))
    }
}

pub use nostrblue_protocol::local_blob::{open_local_blob, seal_local_blob, LOCAL_BLOB_PREFIX};

fn peel_kind_445_content(content: &str, exporter_key: &[u8; 32]) -> Result<Vec<u8>, String> {
    let decoded = BASE64_STANDARD
        .decode(content.trim())
        .map_err(|e| format!("kind-445 content is not valid base64: {e}"))?;
    if decoded.len() < MIN_SEALED_GROUP_BYTES {
        return Err(format!(
            "kind-445 decoded payload too short ({} bytes, need at least {MIN_SEALED_GROUP_BYTES})",
            decoded.len()
        ));
    }
    let (nonce, ciphertext) = decoded.split_at(NONCE_LEN);
    let cipher = ChaCha20Poly1305::new_from_slice(exporter_key)
        .map_err(|e| format!("init ChaCha20Poly1305: {e}"))?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: b"",
            },
        )
        .map_err(|_| {
            "kind-445 outer ChaCha20Poly1305 decryption failed (wrong epoch or tampered)".to_string()
        })
}

fn decode_key_package_content(event: &Event) -> Result<Vec<u8>, String> {
    let encoding = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("encoding"))
        .and_then(|t| t.as_slice().get(1))
        .map(String::as_str);

    let trimmed = event.content.trim();
    match encoding {
        Some("hex") => hex::decode(trimmed).map_err(|e| format!("decode hex KeyPackage: {e}")),
        _ => BASE64_STANDARD
            .decode(trimmed)
            .or_else(|_| hex::decode(trimmed))
            .map_err(|e| format!("decode KeyPackage payload: {e}")),
    }
}

/// Extract the lowercase 64-char hex Nostr pubkey from an MLS `BasicCredential`.
///
/// Supports both the current 32-byte raw x-only secp256k1 identity and legacy
/// 64-byte ASCII hex UTF-8 credentials (for backwards-compatible reading).
fn extract_basic_credential_identity(credential: &Credential) -> Result<String, String> {
    let basic = BasicCredential::try_from(credential.clone())
        .map_err(|e| format!("MLS credential is not Basic: {e:?}"))?;
    let raw = basic.identity();
    if raw.len() == 32 {
        let pk = PublicKey::from_slice(raw)
            .map_err(|e| format!("invalid 32-byte BasicCredential pubkey: {e}"))?;
        return Ok(pk.to_hex());
    }
    if raw.len() == 64 {
        let s = std::str::from_utf8(raw)
            .map_err(|e| format!("legacy 64-byte BasicCredential is not UTF-8: {e}"))?;
        let pk = PublicKey::parse(s)
            .map_err(|e| format!("legacy 64-byte BasicCredential is not valid hex pubkey: {e}"))?;
        return Ok(pk.to_hex());
    }
    Err(format!(
        "MLS BasicCredential identity must be 32 raw bytes, got {} bytes",
        raw.len()
    ))
}

fn is_admin_pubkey(data: &MarmotGroupData, pubkey_hex: &str) -> bool {
    data.admin_pubkeys
        .iter()
        .any(|a| a.eq_ignore_ascii_case(pubkey_hex))
}

fn is_mandatory_group_component(component_id: u16) -> bool {
    matches!(
        component_id,
        COMP_APP_COMPONENTS
            | COMP_GROUP_PROFILE
            | COMP_GROUP_ADMIN_POLICY
            | COMP_NOSTR_ROUTING
            | COMP_ACCOUNT_IDENTITY_PROOF_V2
            | COMP_GROUP_LIFECYCLE
    )
}

/// Explicit allowlist predicate for `CommitBuilder::build` so admin commits
/// include our own inline proposals (`ProposalOrRefType::Proposal`) while never
/// blindly sweeping queued privileged proposals from non-admin members.
fn allow_safe_pending_proposal(qp: &QueuedProposal) -> bool {
    qp.proposal_or_ref_type() == ProposalOrRefType::Proposal
        || matches!(qp.proposal(), Proposal::SelfRemove | Proposal::Update(_))
}

fn classify_group_profile(
    extensions: &Extensions<GroupContext>,
) -> Result<GroupProtocolProfile, String> {
    let has_current = extensions.app_data_dictionary().is_some();
    let has_legacy = extensions.unknown(MARMOT_GROUP_DATA_EXT_TYPE).is_some();
    match (has_current, has_legacy) {
        (true, true) => Err(
            "rejecting hybrid MLS group carrying both 0x0006 AppDataDictionary and legacy 0xF2EE"
                .to_string(),
        ),
        (true, false) => Ok(GroupProtocolProfile::Current),
        (false, true) => Ok(GroupProtocolProfile::Legacy),
        (false, false) => Err(
            "MLS group has neither 0x0006 AppDataDictionary nor legacy 0xF2EE GroupData".to_string(),
        ),
    }
}

fn verify_leaf_account_identity_proof(
    leaf: &LeafNode,
    expected_profile: GroupProtocolProfile,
) -> Result<(), String> {
    let identity_hex = extract_basic_credential_identity(leaf.credential())?;
    let pk = PublicKey::parse(&identity_hex)
        .map_err(|e| format!("invalid pubkey `{identity_hex}` in MLS leaf: {e}"))?;
    let dict = leaf
        .extensions()
        .app_data_dictionary()
        .map(|ext| ext.dictionary());
    let v2_proof = dict.and_then(|d| d.get(&COMP_ACCOUNT_IDENTITY_PROOF_V2));
    let legacy_proof = leaf
        .extensions()
        .unknown(LEGACY_ACCOUNT_IDENTITY_PROOF_EXT_TYPE);
    if v2_proof.is_some() && legacy_proof.is_some() {
        return Err(format!(
            "MLS leaf for `{identity_hex}` mixes current 0x8009 and legacy 0xF2F1 identity proofs"
        ));
    }
    match expected_profile {
        GroupProtocolProfile::Current => match v2_proof {
            Some(proof_bytes) => {
                verify_account_identity_proof_v2(
                    proof_bytes,
                    &pk.to_bytes(),
                    leaf.signature_key().as_slice(),
                )?;
                Ok(())
            }
            None => Err(format!(
                "MLS leaf for `{identity_hex}` is missing mandatory 0x8009 account identity proof"
            )),
        },
        GroupProtocolProfile::Legacy => match legacy_proof {
            Some(ext) => {
                verify_legacy_account_identity_proof_f2f1(
                    &ext.0,
                    &pk.to_bytes(),
                    leaf.signature_key().as_slice(),
                )?;
                Ok(())
            }
            None => Err(format!(
                "legacy 0xF2EE MLS leaf for `{identity_hex}` is missing mandatory 0xF2F1 account identity proof"
            )),
        },
    }
}

fn verify_all_ratchet_tree_leaves(
    group: &MlsGroup,
    expected_profile: GroupProtocolProfile,
) -> Result<(), String> {
    let tree = group.export_ratchet_tree();
    for leaf in tree.leaves() {
        verify_leaf_account_identity_proof(leaf, expected_profile)?;
    }
    Ok(())
}

fn sender_pubkey_hex(group: &MlsGroup, sender: &Sender) -> Option<String> {
    match sender {
        Sender::Member(leaf_index) => group
            .member(*leaf_index)
            .and_then(|cred| extract_basic_credential_identity(cred).ok()),
        _ => None,
    }
}

fn validate_proposal_authorization(
    group: &MlsGroup,
    group_data: &MarmotGroupData,
    expected_profile: GroupProtocolProfile,
    proposal: &Proposal,
    proposal_sender: &Sender,
    committer_is_admin: Option<bool>,
) -> Result<(), String> {
    let proposer_pk = sender_pubkey_hex(group, proposal_sender);
    let proposer_is_admin = proposer_pk
        .as_deref()
        .is_some_and(|pk| is_admin_pubkey(group_data, pk));
    let admin_authorized = proposer_is_admin && committer_is_admin.unwrap_or(true);

    match proposal {
        Proposal::SelfRemove => Ok(()),
        Proposal::Update(update) => {
            let expected_sender = proposer_pk.ok_or_else(|| {
                "MLS Update proposal sender has no valid BasicCredential".to_string()
            })?;
            let updated_pk = extract_basic_credential_identity(update.leaf_node().credential())?;
            if !updated_pk.eq_ignore_ascii_case(&expected_sender) {
                return Err(format!(
                    "rejecting MLS Update proposal changing BasicCredential identity from `{expected_sender}` to `{updated_pk}`"
                ));
            }
            verify_leaf_account_identity_proof(update.leaf_node(), expected_profile)
        }
        Proposal::Remove(remove) => {
            if matches!(proposal_sender, Sender::Member(idx) if *idx == remove.removed())
                || admin_authorized
            {
                Ok(())
            } else {
                Err("rejecting non-admin MLS Remove proposal for another member".to_string())
            }
        }
        Proposal::Add(add) => {
            if !admin_authorized {
                return Err("rejecting non-admin MLS Add proposal".to_string());
            }
            verify_leaf_account_identity_proof(add.key_package().leaf_node(), expected_profile)
        }
        Proposal::AppDataUpdate(_) => {
            if !admin_authorized {
                return Err("rejecting non-admin MLS AppDataUpdate proposal".to_string());
            }
            Ok(())
        }
        Proposal::GroupContextExtensions(gce) => {
            if !admin_authorized {
                return Err(
                    "rejecting non-admin MLS GroupContextExtensions proposal".to_string(),
                );
            }
            let next_profile = classify_group_profile(gce.extensions())?;
            if expected_profile == GroupProtocolProfile::Current
                && next_profile == GroupProtocolProfile::Legacy
            {
                return Err(
                    "rejecting MLS GroupContextExtensions downgrade from 0x0006 to legacy 0xF2EE"
                        .to_string(),
                );
            }
            Ok(())
        }
        Proposal::ReInit(_)
        | Proposal::ExternalInit(_)
        | Proposal::PreSharedKey(_)
        | Proposal::AppEphemeral(_)
        | Proposal::Custom(_) => Err(format!(
            "rejecting unsupported MLS proposal type {:?}",
            proposal.proposal_type()
        )),
    }
}

fn validate_staged_commit(
    group: &MlsGroup,
    current_group_data: &MarmotGroupData,
    sender_identity: &str,
    staged_commit: &StagedCommit,
) -> Result<MarmotGroupData, String> {
    if current_group_data.lifecycle == GroupLifecycle::Disbanded {
        return Err("rejecting MLS commit in permanently disbanded group".to_string());
    }
    let current_profile = classify_group_profile(group.extensions())?;
    let next_profile = classify_group_profile(staged_commit.group_context().extensions())?;
    if current_profile == GroupProtocolProfile::Current
        && next_profile == GroupProtocolProfile::Legacy
    {
        return Err(
            "rejecting MLS commit downgrading group profile from 0x0006 to legacy 0xF2EE"
                .to_string(),
        );
    }
    let committer_is_admin = is_admin_pubkey(current_group_data, sender_identity);

    for qp in staged_commit.queued_proposals() {
        validate_proposal_authorization(
            group,
            current_group_data,
            current_profile,
            qp.proposal(),
            qp.sender(),
            Some(committer_is_admin),
        )?;
    }

    if let Some(update_leaf) = staged_commit.update_path_leaf_node() {
        let update_pk = extract_basic_credential_identity(update_leaf.credential())?;
        if !update_pk.eq_ignore_ascii_case(sender_identity) {
            return Err(format!(
                "rejecting MLS commit update path changing BasicCredential identity from `{sender_identity}` to `{update_pk}`"
            ));
        }
        verify_leaf_account_identity_proof(update_leaf, next_profile)?;
    }

    let updated_data = extract_group_data_from_extensions(staged_commit.group_context().extensions())?;
    if updated_data.nostr_group_id != current_group_data.nostr_group_id {
        return Err("rejecting MLS commit that alters immutable nostr_group_id".to_string());
    }
    if updated_data.admin_pubkeys.is_empty() {
        return Err("rejecting MLS commit with empty admin list".to_string());
    }
    Ok(updated_data)
}

fn extract_group_data_from_group(group: &MlsGroup) -> Result<MarmotGroupData, String> {
    extract_group_data_from_extensions(group.extensions())
}

fn extract_group_data_from_extensions(
    extensions: &Extensions<GroupContext>,
) -> Result<MarmotGroupData, String> {
    match classify_group_profile(extensions)? {
        GroupProtocolProfile::Current => {
            let app_dict_ext = extensions
                .app_data_dictionary()
                .expect("Current profile guarantees AppDataDictionary");
            let dict = app_dict_ext.dictionary();
            let routing_bytes = dict.get(&COMP_NOSTR_ROUTING).ok_or_else(|| {
                "GroupContext AppDataDictionary missing 0x8004 routing".to_string()
            })?;
            let (nostr_group_id, relays) = decode_nostr_routing_v1(routing_bytes)?;

            let (name, description) = match dict.get(&COMP_GROUP_PROFILE) {
                Some(bytes) => decode_group_profile_v1(bytes)?,
                None => (String::new(), String::new()),
            };

            let admin_bytes = dict.get(&COMP_GROUP_ADMIN_POLICY).ok_or_else(|| {
                "GroupContext AppDataDictionary missing 0x8003 admin policy".to_string()
            })?;
            let admin_pubkeys = decode_admin_policy_v1(admin_bytes)?
                .into_iter()
                .map(hex::encode)
                .collect();

            let lifecycle = match dict.get(&COMP_GROUP_LIFECYCLE) {
                Some(bytes) => decode_group_lifecycle_v1(bytes)?,
                None => GroupLifecycle::Active,
            };

            let required_components = dict
                .get(&COMP_APP_COMPONENTS)
                .and_then(|b| decode_components_list(b).ok())
                .unwrap_or_default();
            let encrypted_media_v2 = required_components.contains(&COMP_ENCRYPTED_MEDIA_V2)
                || dict.contains(&COMP_ENCRYPTED_MEDIA_V2);

            Ok(MarmotGroupData {
                version: GROUP_DATA_VERSION,
                nostr_group_id,
                name,
                description,
                admin_pubkeys,
                relays,
                lifecycle,
                encrypted_media_v2,
            })
        }
        GroupProtocolProfile::Legacy => {
            let ext = extensions
                .unknown(MARMOT_GROUP_DATA_EXT_TYPE)
                .expect("Legacy profile guarantees 0xF2EE extension");
            MarmotGroupData::decode_tls(&ext.0)
        }
    }
}

fn collect_group_members(group: &MlsGroup) -> Vec<String> {
    let mut members: Vec<String> = group
        .members()
        .filter_map(|m| extract_basic_credential_identity(&m.credential).ok())
        .collect();
    members.sort();
    members.dedup();
    members
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_builder(builder: EventBuilder, keys: &Keys) -> Event {
        builder.finalize(keys).expect("sign event")
    }

    fn sign_unsigned(unsigned: UnsignedEvent, keys: &Keys) -> Event {
        use nostr::event::SignEvent;
        keys.sign_event(unsigned).expect("sign unsigned event")
    }

    fn init_signed_engine(keys: &Keys, now: u64) -> MarmotEngine {
        let mut engine = MarmotEngine::new(keys.public_key().to_hex()).unwrap();
        let req = engine.account_identity_proof_request(now).unwrap();
        let signed = sign_unsigned(req, keys);
        engine.set_signed_account_identity_proof(&signed).unwrap();
        engine
    }

    #[test]
    fn quic_varint_and_app_component_codecs_roundtrip() {
        for v in [0u64, 1, 63, 64, 16_383, 16_384, 1_073_741_823, 1_073_741_824] {
            let mut buf = Vec::new();
            encode_quic_varint(v, &mut buf).unwrap();
            let (dec, used) = decode_quic_varint(&buf).unwrap();
            assert_eq!(dec, v);
            assert_eq!(used, buf.len());
        }
        // Non-canonical 2-byte encoding of 5 must be rejected
        assert!(decode_quic_varint(&[0x40, 0x05]).is_err());

        let ids: BTreeSet<u16> = [0x8001, 0x8003, 0x8004, 0x8009].into_iter().collect();
        let comp_bytes = encode_components_list(&ids);
        assert_eq!(decode_components_list(&comp_bytes).unwrap(), ids);

        let prof = encode_group_profile_v1("MLS Squad", "Private room").unwrap();
        assert_eq!(
            decode_group_profile_v1(&prof).unwrap(),
            ("MLS Squad".to_string(), "Private room".to_string())
        );

        let a = Keys::generate().public_key().to_bytes();
        let b = Keys::generate().public_key().to_bytes();
        let admins = encode_admin_policy_v1(&[b, a, a]).unwrap();
        let dec_admins = decode_admin_policy_v1(&admins).unwrap();
        assert_eq!(dec_admins.len(), 2);
        assert!(dec_admins[0] < dec_admins[1]);

        let gid = [0x42u8; 32];
        let routing = encode_nostr_routing_v1(
            gid,
            &[
                "wss://relay.b.example".to_string(),
                "wss://relay.a.example".to_string(),
                "wss://relay.a.example".to_string(),
            ],
        )
        .unwrap();
        let (dec_gid, dec_relays) = decode_nostr_routing_v1(&routing).unwrap();
        assert_eq!(dec_gid, gid);
        assert_eq!(
            dec_relays,
            vec!["wss://relay.a.example", "wss://relay.b.example"]
        );

        assert_eq!(
            decode_group_lifecycle_v1(&encode_group_lifecycle_v1(GroupLifecycle::Active)).unwrap(),
            GroupLifecycle::Active
        );
        assert_eq!(
            decode_group_lifecycle_v1(&encode_group_lifecycle_v1(GroupLifecycle::Disbanded))
                .unwrap(),
            GroupLifecycle::Disbanded
        );
    }

    #[test]
    fn account_identity_proof_v2_is_104_bytes_and_rejects_forgery() {
        let alice = Keys::generate();
        let mallory = Keys::generate();
        let leaf_sig_pk = vec![0x77u8; 32];
        let now = 1_770_000_000;

        let req = build_account_identity_proof_event(alice.public_key(), &leaf_sig_pk, now).unwrap();
        assert_eq!(req.kind.as_u16(), KIND_ACCOUNT_IDENTITY_PROOF);
        assert_eq!(req.content, ACCOUNT_IDENTITY_PROOF_CONTENT);
        let signed = sign_unsigned(req, &alice);
        let proof = encode_account_identity_proof_v2(&signed, &leaf_sig_pk).unwrap();
        assert_eq!(proof.len(), 104);

        let verified_ts =
            verify_account_identity_proof_v2(&proof, &alice.public_key().to_bytes(), &leaf_sig_pk)
                .unwrap();
        assert_eq!(verified_ts, now);

        // Wrong account pubkey or wrong leaf key must fail
        assert!(verify_account_identity_proof_v2(
            &proof,
            &mallory.public_key().to_bytes(),
            &leaf_sig_pk
        )
        .is_err());
        assert!(verify_account_identity_proof_v2(
            &proof,
            &alice.public_key().to_bytes(),
            &[0x88u8; 32]
        )
        .is_err());
    }

    #[test]
    fn marmot_group_data_legacy_tls_roundtrip() {
        let alice = Keys::generate().public_key().to_hex();
        let data = MarmotGroupData {
            version: 1,
            nostr_group_id: [0xAB; 32],
            name: "Core Devs".to_string(),
            description: "Encrypted MLS room".to_string(),
            admin_pubkeys: vec![alice],
            relays: vec!["wss://relay.damus.io".to_string()],
            lifecycle: GroupLifecycle::Active,
            encrypted_media_v2: false,
        };
        let encoded = data.encode_tls().expect("encode tls");
        let decoded = MarmotGroupData::decode_tls(&encoded).expect("decode tls");
        assert_eq!(decoded, data);
    }

    #[test]
    fn full_current_profile_lifecycle_roundtrip() {
        let alice_keys = Keys::generate();
        let bob_keys = Keys::generate();
        let charlie_keys = Keys::generate();
        let now = 1_770_000_000;

        let mut alice = init_signed_engine(&alice_keys, now);
        let mut bob = init_signed_engine(&bob_keys, now);
        let mut charlie = init_signed_engine(&charlie_keys, now);

        // 1. Bob & Charlie publish current-profile kind-30443 KeyPackages
        let (bob_kp_builder, _kp_ref) = bob.create_key_package_event("slot-bob", now).unwrap();
        let bob_kp_event = sign_builder(bob_kp_builder, &bob_keys);
        assert_eq!(bob_kp_event.kind.as_u16(), KIND_KEY_PACKAGE);
        // Verify exact current-profile tag shape (no `encoding`, no `relays`, has `mls_proposals` + `app_components`)
        assert!(!bob_kp_event
            .tags
            .iter()
            .any(|t| matches!(t.as_slice().first().map(String::as_str), Some("encoding" | "relays"))));
        assert!(bob_kp_event
            .tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("mls_proposals")));
        assert!(bob_kp_event
            .tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("app_components")));

        let (charlie_kp_builder, _) = charlie
            .create_key_package_event("slot-charlie", now)
            .unwrap();
        let charlie_kp_event = sign_builder(charlie_kp_builder, &charlie_keys);

        // 2. Alice creates a current-profile group (AppDataDictionary 0x0006)
        let group = alice
            .create_group(
                "Marmot Squad".to_string(),
                "Forward-secret chat".to_string(),
                vec!["wss://relay.example".to_string()],
                vec![],
            )
            .unwrap();
        assert_eq!(group.epoch, 0);
        assert!(group.encrypted_media_v2);
        assert_eq!(group.lifecycle, GroupLifecycle::Active);
        assert_eq!(group.members, vec![alice_keys.public_key().to_hex()]);

        // 3. Publish-before-apply abort check: stage an add, abort it, verify epoch stays 0!
        let _aborted = alice
            .stage_add_member(&group.mls_group_id_hex, &bob_kp_event, now + 1)
            .unwrap();
        alice.abort_pending_commit(&group.mls_group_id_hex).unwrap();
        assert_eq!(alice.group_summary(&group.mls_group_id_hex).unwrap().epoch, 0);

        // 4. Stage & commit adding Bob -> strict Welcome (`e` ONLY, never both `e` & `i`)
        let bundle = alice
            .stage_add_member(&group.mls_group_id_hex, &bob_kp_event, now + 2)
            .unwrap();
        assert!(validate_kind_444_welcome_tags(&bundle.welcome_rumor_444).is_ok());
        assert!(!bundle
            .welcome_rumor_444
            .tags
            .iter()
            .any(|t| matches!(t.as_slice().first().map(String::as_str), Some("i" | "encoding"))));
        let updated = alice.commit_pending(&group.mls_group_id_hex).unwrap();
        assert_eq!(updated.epoch, 1);

        // 5. Bob joins from Welcome
        let bob_group = bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();
        assert_eq!(bob_group.mls_group_id_hex, group.mls_group_id_hex);
        assert_eq!(bob_group.nostr_group_id_hex, group.nostr_group_id_hex);
        assert_eq!(bob_group.name, "Marmot Squad");
        assert_eq!(bob_group.epoch, 1);
        assert_eq!(bob_group.members.len(), 2);

        // 6. Alice sends a kind-9 message in epoch 1 (delayed), then rotates to epoch 2!
        let (delayed_ep1_msg, local_msg1) = alice
            .encrypt_group_message(&group.mls_group_id_hex, "Delayed epoch-1 msg", now + 3)
            .unwrap();
        assert_eq!(delayed_ep1_msg.created_at.as_secs(), now + 3);
        assert_eq!(local_msg1.kind, KIND_INNER_CHAT_RUMOR);

        // Rotate to epoch 2 and apply on Bob FIRST
        let (rot_commit, new_ep) = alice
            .stage_self_update(&group.mls_group_id_hex, now + 4)
            .unwrap();
        assert_eq!(new_ep, 2);
        alice.commit_pending(&group.mls_group_id_hex).unwrap();
        match bob.process_group_event(&rot_commit).unwrap() {
            MarmotProcessedEvent::EpochAdvanced { new_epoch, .. } => assert_eq!(new_epoch, 2),
            other => panic!("expected EpochAdvanced, got {other:?}"),
        }

        // Bob STILL decrypts the delayed epoch-1 message thanks to max_past_epochs + retained exporter keys!
        match bob.process_group_event(&delayed_ep1_msg).unwrap() {
            MarmotProcessedEvent::ApplicationMessage(dec) => {
                assert_eq!(dec.event_id, local_msg1.event_id);
                assert_eq!(dec.content, "Delayed epoch-1 msg");
                assert_eq!(dec.epoch, 1);
            }
            other => panic!("expected delayed ApplicationMessage, got {other:?}"),
        }

        // 7. Snapshot v2 roundtrip preserves proof + retained keys
        let snap = bob.export_snapshot().unwrap();
        let mut bob_reloaded = MarmotEngine::import_snapshot(&snap).unwrap();
        assert!(bob_reloaded.has_account_identity_proof());

        // 8. Admin metadata edit (AppDataUpdate 0x8001) propagates to Bob
        let (meta_commit, _) = alice
            .stage_update_group_metadata(
                &group.mls_group_id_hex,
                Some("Renamed Squad".to_string()),
                None,
                None,
                None,
                false,
                now + 5,
            )
            .unwrap();
        alice.commit_pending(&group.mls_group_id_hex).unwrap();
        bob_reloaded.process_group_event(&meta_commit).unwrap();
        assert_eq!(
            bob_reloaded
                .group_summary(&group.mls_group_id_hex)
                .unwrap()
                .name,
            "Renamed Squad"
        );

        // 9. Add Charlie, then Bob leaves via SelfRemove (works because PURE_PLAINTEXT_WIRE_FORMAT_POLICY!)
        let bundle_c = alice
            .add_member(&group.mls_group_id_hex, &charlie_kp_event, now + 6)
            .unwrap();
        bob_reloaded
            .process_group_event(&bundle_c.commit_event_445)
            .unwrap();
        let _ = charlie
            .join_from_welcome(&bundle_c.welcome_rumor_444)
            .unwrap();

        let bob_self_remove = bob_reloaded
            .create_self_remove(&group.mls_group_id_hex, now + 7)
            .unwrap();
        match alice.process_group_event(&bob_self_remove).unwrap() {
            MarmotProcessedEvent::ProposalQueued { .. } => {}
            other => panic!("expected ProposalQueued for SelfRemove, got {other:?}"),
        }

        // 10. Admin removes Charlie, then disbands group (`0x800c`)
        let (remove_c, _) = alice
            .stage_remove_member(
                &group.mls_group_id_hex,
                &charlie_keys.public_key().to_hex(),
                now + 8,
            )
            .unwrap();
        let after_rm = alice.commit_pending(&group.mls_group_id_hex).unwrap();
        assert!(!after_rm.members.contains(&charlie_keys.public_key().to_hex()));
        let _ = remove_c;

        let (_disband_commit, _) = alice
            .stage_update_group_metadata(
                &group.mls_group_id_hex,
                None,
                None,
                None,
                None,
                true,
                now + 9,
            )
            .unwrap();
        let disbanded = alice.commit_pending(&group.mls_group_id_hex).unwrap();
        assert_eq!(disbanded.lifecycle, GroupLifecycle::Disbanded);
        assert!(alice
            .encrypt_group_message(&group.mls_group_id_hex, "blocked", now + 10)
            .is_err());
    }

    #[test]
    fn strict_validation_rejects_malformed_welcome_and_inner_app_event() {
        let sender = Keys::generate();
        let mut bad_welcome = EventBuilder::new(Kind::Custom(KIND_WELCOME_RUMOR), "AAAA")
            .tag(Tag::custom("e", ["a".repeat(64)]))
            .tag(Tag::custom("i", ["b".repeat(64)]))
            .finalize_unsigned(sender.public_key());
        bad_welcome.ensure_id();
        assert!(validate_kind_444_welcome_tags(&bad_welcome).is_err());

        // Inner MarmotAppEvent MUST reject `sig` / unknown fields and missing `id`
        let with_sig = r#"{"id":"0000000000000000000000000000000000000000000000000000000000000000","pubkey":"0000000000000000000000000000000000000000000000000000000000000000","created_at":1,"kind":9,"tags":[],"content":"hi","sig":"00"}"#;
        assert!(serde_json::from_str::<MarmotAppEvent>(with_sig).is_err());

        let missing_id = r#"{"pubkey":"0000000000000000000000000000000000000000000000000000000000000000","created_at":1,"kind":9,"tags":[],"content":"hi"}"#;
        assert!(serde_json::from_str::<MarmotAppEvent>(missing_id).is_err());

        // Forged KeyPackage impersonation MUST fail
        let alice = init_signed_engine(&sender, 1_770_000_000);
        let mallory = Keys::generate();
        let (kp_b, _) = alice.create_key_package_event("default", 1_770_000_000).unwrap();
        let forged = sign_builder(kp_b, &mallory);
        assert!(alice.parse_and_validate_key_package(&forged).is_err());

        // Local at-rest blob encryption binds AAD to the storage key
        let mk = [0x33u8; 32];
        let sealed = seal_local_blob(&mk, "slot-a", "top secret mls history").unwrap();
        assert!(sealed.starts_with(LOCAL_BLOB_PREFIX));
        assert_eq!(
            open_local_blob(&mk, "slot-a", &sealed).unwrap(),
            "top secret mls history"
        );
        assert!(open_local_blob(&mk, "slot-b", &sealed).is_err());
        assert!(open_local_blob(&[0x44u8; 32], "slot-a", &sealed).is_err());
    }

    #[test]
    fn incoming_commits_enforce_admin_auth_and_allow_non_admin_self_update_and_self_remove() {
        let now = 1_770_000_000;
        let alice_keys = Keys::generate();
        let bob_keys = Keys::generate();
        let charlie_keys = Keys::generate();
        let mut alice = init_signed_engine(&alice_keys, now);
        let mut bob = init_signed_engine(&bob_keys, now);
        let charlie = init_signed_engine(&charlie_keys, now);

        let group = alice
            .create_group(
                "Authz Group".to_string(),
                String::new(),
                vec!["wss://relay.damus.io".to_string()],
                vec![],
            )
            .unwrap();
        let (bob_kp_b, _) = bob.create_key_package_event("default", now + 1).unwrap();
        let bob_kp_ev = sign_builder(bob_kp_b, &bob_keys);
        let bundle = alice
            .add_member(&group.mls_group_id_hex, &bob_kp_ev, now + 2)
            .unwrap();
        bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap();

        // 1. Non-admin Bob CAN perform a PCS SelfUpdate commit (carrying valid 0x8009 leaf).
        let (bob_self_update, _) = bob
            .self_update(&group.mls_group_id_hex, now + 3)
            .unwrap();
        let res = alice.process_group_event(&bob_self_update).unwrap();
        assert!(matches!(res, MarmotProcessedEvent::EpochAdvanced { .. }));

        // 2. Non-admin Bob tries to craft a forged MLS Remove commit kicking admin Alice.
        let forged_remove = {
            let mut bob_group = bob.load_group(&group.mls_group_id_hex).unwrap();
            let pre_key = bob.export_group_event_key(&bob_group).unwrap();
            let alice_leaf = bob_group
                .members()
                .find(|m| {
                    extract_basic_credential_identity(&m.credential)
                        .is_ok_and(|id| id == alice_keys.public_key().to_hex())
                })
                .unwrap()
                .index;
            let commit_bundle = bob_group
                .commit_builder()
                .propose_removals(vec![alice_leaf])
                .load_psks(bob.provider.storage())
                .unwrap()
                .build(
                    bob.provider.rand(),
                    bob.provider.crypto(),
                    &bob.signer,
                    |_| true,
                )
                .unwrap()
                .stage_commit(&bob.provider)
                .unwrap();
            let bytes = commit_bundle.into_commit().tls_serialize_detached().unwrap();
            bob.abort_pending_commit(&group.mls_group_id_hex).unwrap();
            bob.seal_kind_445(&group.nostr_group_id_hex, &pre_key, &bytes, now + 4)
                .unwrap()
        };
        let err = alice.process_group_event(&forged_remove).unwrap_err();
        assert!(
            err.contains("non-admin"),
            "expected non-admin rejection, got: {err}"
        );

        // 3. Non-admin Bob tries to craft a forged MLS Add commit adding Charlie.
        let (charlie_kp_b, _) = charlie
            .create_key_package_event("default", now + 4)
            .unwrap();
        let charlie_kp_ev = sign_builder(charlie_kp_b, &charlie_keys);
        let (charlie_kp, _) = alice.parse_and_validate_key_package(&charlie_kp_ev).unwrap();
        let forged_add = {
            let mut bob_group = bob.load_group(&group.mls_group_id_hex).unwrap();
            let pre_key = bob.export_group_event_key(&bob_group).unwrap();
            let (commit_out, _, _) = bob_group
                .add_members(&bob.provider, &bob.signer, &[charlie_kp])
                .unwrap();
            let bytes = commit_out.tls_serialize_detached().unwrap();
            bob.abort_pending_commit(&group.mls_group_id_hex).unwrap();
            bob.seal_kind_445(&group.nostr_group_id_hex, &pre_key, &bytes, now + 5)
                .unwrap()
        };
        let err = alice.process_group_event(&forged_add).unwrap_err();
        assert!(
            err.contains("non-admin"),
            "expected non-admin Add rejection, got: {err}"
        );

        // 4. Non-admin Bob CAN send a SelfRemove proposal, and Alice accepts & queues it.
        let self_rm = bob
            .create_self_remove(&group.mls_group_id_hex, now + 6)
            .unwrap();
        let queued = alice.process_group_event(&self_rm).unwrap();
        assert!(matches!(queued, MarmotProcessedEvent::ProposalQueued { .. }));

        // 5. When admin Alice removes Bob, Bob's engine evicts the group from group_index.
        let (rm_bob_commit, _) = alice
            .stage_remove_member(
                &group.mls_group_id_hex,
                &bob_keys.public_key().to_hex(),
                now + 7,
            )
            .unwrap();
        alice.commit_pending(&group.mls_group_id_hex).unwrap();
        let bob_res = bob.process_group_event(&rm_bob_commit).unwrap();
        assert!(matches!(bob_res, MarmotProcessedEvent::EpochAdvanced { .. }));
        assert!(
            bob.list_groups().is_empty(),
            "removed member must evict inactive group from group_index"
        );
    }

    #[test]
    fn incoming_welcome_rejects_missing_or_forged_0x8009_proof() {
        let now = 1_770_000_000;
        let victim_keys = Keys::generate();
        let attacker_keys = Keys::generate();
        let bob_keys = Keys::generate();
        let mut bob = init_signed_engine(&bob_keys, now);

        // Attacker builds an engine claiming victim_keys' Nostr pubkey with a forged/wrong 0x8009 proof.
        let mut forged_attacker = MarmotEngine::new(victim_keys.public_key().to_hex()).unwrap();
        let fake_req = forged_attacker.account_identity_proof_request(now).unwrap();
        // Sign with attacker_keys instead of victim_keys, then stuff wrong pubkey bytes.
        let attacker_sig = sign_unsigned(
            EventBuilder::new(Kind::Custom(KIND_ACCOUNT_IDENTITY_PROOF), "fake")
                .finalize_unsigned(attacker_keys.public_key()),
            &attacker_keys,
        );
        let mut bogus_proof = Vec::with_capacity(104);
        bogus_proof.extend_from_slice(&victim_keys.public_key().to_bytes());
        bogus_proof.extend_from_slice(&now.to_be_bytes());
        bogus_proof.extend_from_slice(&attacker_sig.sig.to_bytes());
        let _ = fake_req;
        forged_attacker.account_identity_proof_v2 = Some(bogus_proof);

        let group = forged_attacker
            .create_group(
                "Impersonated".to_string(),
                String::new(),
                vec!["wss://relay.damus.io".to_string()],
                vec![],
            )
            .unwrap();
        let (bob_kp_b, _) = bob.create_key_package_event("default", now + 1).unwrap();
        let bob_kp_ev = sign_builder(bob_kp_b, &bob_keys);
        let bundle = forged_attacker
            .add_member(&group.mls_group_id_hex, &bob_kp_ev, now + 2)
            .unwrap();

        let err = bob.join_from_welcome(&bundle.welcome_rumor_444).unwrap_err();
        assert!(
            err.contains("0x8009"),
            "expected 0x8009 rejection on forged Welcome, got: {err}"
        );
        assert!(bob.list_groups().is_empty());
    }
}
