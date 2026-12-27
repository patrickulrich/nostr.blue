use super::*;
use nostr::event::{Event, EventBuilder, EventId, FinalizeUnsignedEvent, Kind, Signature, Tag, Tags, UnsignedEvent};
use nostr::key::PublicKey;
use nostr::types::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use tls_codec::{DeserializeBytes, Serialize as TlsSerializeTrait, VLBytes};
use url::Url;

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
pub(super) enum GroupProtocolProfile {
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
    let expected_cs = u16::from(DEFAULT_CIPHERSUITE);
    let expected_sig_scheme = DEFAULT_CIPHERSUITE.signature_algorithm() as u16;
    if ciphersuite != expected_cs || sig_scheme != expected_sig_scheme {
        return Err(format!(
            "0xF2F1 legacy proof ciphersuite/signature_scheme mismatch (expected 0x{expected_cs:04x}/0x{expected_sig_scheme:04x}, got 0x{ciphersuite:04x}/0x{sig_scheme:04x})"
        ));
    }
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
        let (relays_vl, trailing) = Vec::<VLBytes>::tls_deserialize_bytes(rest)
            .map_err(|e| format!("decode relays: {e}"))?;
        if !trailing.is_empty() {
            return Err("legacy 0xF2EE group data has trailing bytes".to_string());
        }

        let name_bytes: Vec<u8> = name_vl.into();
        if name_bytes.len() > GROUP_PROFILE_NAME_MAX_LEN {
            return Err(format!(
                "legacy 0xF2EE group name exceeds {GROUP_PROFILE_NAME_MAX_LEN} bytes"
            ));
        }
        let desc_bytes: Vec<u8> = desc_vl.into();
        if desc_bytes.len() > GROUP_PROFILE_DESCRIPTION_MAX_LEN {
            return Err(format!(
                "legacy 0xF2EE group description exceeds {GROUP_PROFILE_DESCRIPTION_MAX_LEN} bytes"
            ));
        }
        let name = String::from_utf8(name_bytes)
            .map_err(|e| format!("invalid utf8 group name: {e}"))?;
        let description = String::from_utf8(desc_bytes)
            .map_err(|e| format!("invalid utf8 group description: {e}"))?;
        if admins_vl.is_empty() || admins_vl.len() > 256 {
            return Err("legacy 0xF2EE group data has invalid admin list count".to_string());
        }
        let mut admin_pubkeys = Vec::with_capacity(admins_vl.len());
        for v in admins_vl {
            let b: Vec<u8> = v.into();
            if b.len() != 32 {
                return Err(format!(
                    "legacy 0xF2EE admin pubkey must be 32 bytes, got {}",
                    b.len()
                ));
            }
            admin_pubkeys.push(hex::encode(b));
        }
        if relays_vl.is_empty() || relays_vl.len() > NOSTR_ROUTING_MAX_RELAYS {
            return Err(format!(
                "legacy 0xF2EE group data must contain 1..={NOSTR_ROUTING_MAX_RELAYS} relays"
            ));
        }
        let mut relays = Vec::with_capacity(relays_vl.len());
        for v in relays_vl {
            let s = String::from_utf8(v.into())
                .map_err(|e| format!("legacy 0xF2EE relay URL invalid utf8: {e}"))?;
            let trimmed = s.trim();
            validate_nostr_relay_url(trimmed)?;
            relays.push(trimmed.to_string());
        }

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
            .map(Tag::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("invalid inner MarmotAppEvent tag: {e}"))?;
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
    /// Outer ChaCha20-Poly1305 peel failed for a joined group (likely future epoch
    /// awaiting an intervening Commit). Callers should buffer ONLY this variant.
    PeelDeferred {
        mls_group_id_hex: String,
        nostr_group_id_hex: String,
    },
    Ignored,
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
/// - Strict `e` XOR `i` (exactly one `e` or one `i` tag, never both, never neither,
///   no duplicates, and value must be 64-char hex).
/// - Must carry a valid `relays` tag with `1..=16` `ws://`/`wss://` URLs each ≤512 bytes.
pub fn validate_kind_444_welcome_tags(rumor: &UnsignedEvent) -> Result<(), String> {
    if rumor.kind.as_u16() != KIND_WELCOME_RUMOR {
        return Err(format!(
            "expected Welcome rumor kind {KIND_WELCOME_RUMOR}, got {}",
            rumor.kind.as_u16()
        ));
    }
    let mut e_count = 0usize;
    let mut i_count = 0usize;
    let mut valid_relays_tag = false;

    for tag in rumor.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            continue;
        };
        match name {
            "e" => {
                e_count += 1;
                if slice.len() < 2
                    || slice[1].len() != 64
                    || !slice[1].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("Welcome rumor `e` tag must be 64-char hex event ID".to_string());
                }
            }
            "i" => {
                i_count += 1;
                if slice.len() < 2
                    || slice[1].len() != 64
                    || !slice[1].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(
                        "Welcome rumor `i` tag must be 64-char hex KeyPackageRef".to_string(),
                    );
                }
            }
            "relays" => {
                let raw_relays: Vec<String> = slice.iter().skip(1).cloned().collect();
                if raw_relays.is_empty() || raw_relays.len() > NOSTR_ROUTING_MAX_RELAYS {
                    return Err(format!(
                        "Welcome rumor `relays` tag must contain 1..={NOSTR_ROUTING_MAX_RELAYS} URLs"
                    ));
                }
                for r in &raw_relays {
                    let trimmed = r.trim();
                    validate_nostr_relay_url(trimmed).map_err(|e| {
                        format!("Welcome rumor `relays` tag contains invalid relay URL: {e}")
                    })?;
                }
                valid_relays_tag = true;
            }
            _ => {}
        }
    }

    if e_count > 1 || i_count > 1 {
        return Err("Welcome rumor must not contain duplicate `e` or `i` tags".to_string());
    }
    if (e_count == 1 && i_count == 1) || (e_count == 0 && i_count == 0) {
        return Err("Welcome rumor must contain exactly one of `e` or `i` tags (XOR)".to_string());
    }
    if !valid_relays_tag {
        return Err("Welcome rumor is missing required `relays` tag".to_string());
    }
    Ok(())
}

