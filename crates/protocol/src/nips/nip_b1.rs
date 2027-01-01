//! NIP-B1: BOLT12 Offers (`kind:10058`), Zap Intents (`kind:9737`), and
//! Cryptographically Verifiable BOLT12 Zaps (`kind:9736`).
//!
//! Pure-Rust implementation built strictly on workspace `secp256k1 0.30` and
//! `sha2` (zero `lightning` or `cdk` dependencies in main Web WASM targets).
//!
//! Wire constants specific to the `lightning/bolts#1346` BOLT12 payer-proof
//! specification are isolated inside [`bolts1346_constants`] so any upstream
//! finalization change is a single-location update.

use std::collections::HashSet;

use nostr::event::{Event, EventBuilder, EventId, Kind, Tag};
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use secp256k1::schnorr::Signature as SchnorrSignature;
use secp256k1::{PublicKey as SecpPublicKey, Secp256k1};
use sha2::{Digest, Sha256};

use crate::nips::bolt12::{
    self, decode_bolt12_bech32_with_hrp, encode_bigsize, read_bigsize, read_tu64,
};

pub use crate::nips::bolt12::resolve_bip321_bolt12_amount;

/// Replaceable BOLT12 Offer List event kind (NIP-B1).
pub const KIND_BOLT12_OFFER_LIST: u16 = 10058;
/// Signed pre-payment BOLT12 Zap Intent event kind (NIP-B1, embedded in `kind:9736` `description`).
pub const KIND_BOLT12_ZAP_INTENT: u16 = 9737;
/// Public BOLT12 Zap proof event kind (NIP-B1).
pub const KIND_BOLT12_ZAP: u16 = 9736;
/// Required prefix for `invreq_payer_note` binding an `lnp1…` proof to a `kind:9737` intent ID.
pub const INVREQ_PAYER_NOTE_PREFIX: &str = "nostr:nipB1:";

pub use bolts1346_constants::{
    TAG_INVOICE_SIGNATURE, TAG_LN_BRANCH, TAG_LN_LEAF, TAG_LN_NONCE, TAG_PAYER_PROOF_SIGNATURE,
};

/// Isolated BOLT12 + `lightning/bolts#1346` wire/TLV/tag constants.
///
/// Keeping all draft payer-proof wire constants and signature-scope predicates
/// in this single module makes any upstream `lightning/bolts#1346` merge change
/// a 1-place update.
pub mod bolts1346_constants {
    /// Bech32 human-readable part for BOLT12 payer proofs (`lnp1…`).
    pub const HRP_PAYER_PROOF: &str = "lnp";

    /// BOLT12 Merkle leaf hash tag.
    pub const TAG_LN_LEAF: &[u8] = b"LnLeaf";
    /// BOLT12 Merkle nonce hash tag prefix (concatenated with the first signable TLV record bytes).
    pub const TAG_LN_NONCE: &[u8] = b"LnNonce";
    /// BOLT12 Merkle internal branch hash tag.
    pub const TAG_LN_BRANCH: &[u8] = b"LnBranch";
    /// BOLT12 invoice BIP-340 Schnorr signature tagged-hash domain separator (`"lightning" || "invoice" || "signature"`).
    pub const TAG_INVOICE_SIGNATURE: &[u8] = b"lightninginvoicesignature";
    /// BOLT12 payer-proof BIP-340 Schnorr signature tagged-hash domain separator (`"lightning" || "payer_proof" || "proof_signature"`).
    pub const TAG_PAYER_PROOF_SIGNATURE: &[u8] = b"lightningpayer_proofproof_signature";

    /// BOLT12 `invreq_metadata` TLV type (implied first omitted position in compact payer proofs).
    pub const TLV_INVREQ_METADATA: u64 = 0;
    /// BOLT12 `offer_chains` TLV type (sequence of 32-byte genesis chain hashes).
    pub const TLV_OFFER_CHAINS: u64 = 2;
    /// BOLT12 `invreq_chain` TLV type (32-byte genesis chain hash; omitted for Bitcoin mainnet).
    pub const TLV_INVREQ_CHAIN: u64 = 80;
    /// BOLT12 `invreq_payer_id` TLV type (33-byte compressed secp256k1 pubkey).
    pub const TLV_INVREQ_PAYER_ID: u64 = 88;
    /// BOLT12 `invreq_payer_note` TLV type (UTF-8 payer note carrying `nostr:nipB1:<intent_id>`).
    pub const TLV_INVREQ_PAYER_NOTE: u64 = 89;
    /// BOLT12 `invoice_paths` TLV type (blinded payment paths).
    pub const TLV_INVOICE_PATHS: u64 = 160;
    /// BOLT12 `invoice_created_at` TLV type (`tu64` UNIX seconds).
    pub const TLV_INVOICE_CREATED_AT: u64 = 164;
    /// BOLT12 `invoice_payment_hash` TLV type (32-byte SHA-256 payment hash).
    pub const TLV_INVOICE_PAYMENT_HASH: u64 = 168;
    /// BOLT12 `invoice_amount` TLV type (`tu64` millisatoshis).
    pub const TLV_INVOICE_AMOUNT: u64 = 170;
    /// BOLT12 `invoice_node_id` TLV type (33-byte compressed secp256k1 signing node pubkey).
    pub const TLV_INVOICE_NODE_ID: u64 = 176;

    /// BOLT12 invoice signature TLV type (64-byte BIP-340 Schnorr signature).
    pub const TLV_SIGNATURE: u64 = 240;
    /// `lightning/bolts#1346` payer proof signature TLV type (64-byte BIP-340 Schnorr signature).
    pub const TLV_PROOF_SIGNATURE: u64 = 241;
    /// `lightning/bolts#1346` payment preimage TLV type (32-byte preimage whose SHA-256 equals `invoice_payment_hash`).
    pub const TLV_PROOF_PREIMAGE: u64 = 243;
    /// `lightning/bolts#1346` omitted Merkle subtree hashes TLV type (`32*k` bytes, left-to-right pre-order).
    pub const TLV_PROOF_MISSING_HASHES: u64 = 245;
    /// `lightning/bolts#1346` per-included-TLV `LnNonce` leaf hashes TLV type (`32*n` bytes, ascending TLV order).
    pub const TLV_PROOF_LEAF_HASHES: u64 = 247;
    /// `lightning/bolts#1346` minimally-renumbered omitted TLV types (`*bigsize`, excluding implied type `0`).
    pub const TLV_PROOF_OMITTED_TLVS: u64 = 249;

    /// Start of the BOLT12 signature TLV range excluded from invoice Merkle trees (`240..=1000`).
    pub const SIGNATURE_TLV_START: u64 = 240;
    /// Inclusive end of the BOLT12 signature TLV range (`240..=1000`).
    pub const SIGNATURE_TLV_END_INCLUSIVE: u64 = 1000;
    /// Start of the BOLT12 experimental signable TLV range (`>= 1_000_000_000`).
    pub const EXPERIMENTAL_TLV_START: u64 = 1_000_000_000;

    /// Whether `tlv_type` participates in the BOLT12 invoice Merkle tree (`< 240 || >= 1_000_000_000`).
    #[inline]
    pub const fn is_invoice_signable_tlv(tlv_type: u64) -> bool {
        tlv_type < SIGNATURE_TLV_START || tlv_type >= EXPERIMENTAL_TLV_START
    }

    /// Whether `tlv_type` belongs to the BOLT12 offer TLV ranges (`1..80` or
    /// `1_000_000_000..2_000_000_000`).
    #[inline]
    pub const fn is_offer_tlv(tlv_type: u64) -> bool {
        (tlv_type >= 1 && tlv_type < TLV_INVREQ_CHAIN)
            || (tlv_type >= EXPERIMENTAL_TLV_START && tlv_type < 2_000_000_000)
    }

    /// Whether `tlv_type` participates in the `payer_proof` Merkle tree signed by `proof_signature` (TLV 241).
    ///
    /// Includes all disclosed invoice TLVs plus the `proof_*` metadata TLVs (`proof_preimage`,
    /// `proof_missing_hashes`, `proof_leaf_hashes`, `proof_omitted_tlvs`) while excluding
    /// signature TLVs (`signature = 240`, `proof_signature = 241`) so `proof_signature`
    /// cryptographically binds the selective disclosure and payment preimage.
    #[inline]
    pub const fn is_payer_proof_signable_tlv(tlv_type: u64) -> bool {
        tlv_type != TLV_SIGNATURE && tlv_type != TLV_PROOF_SIGNATURE
    }
}

// ---------------------------------------------------------------------------
// Cryptographic primitives: BIP-340 tagged hash & BOLT12 Merkle tree
// ---------------------------------------------------------------------------

/// Compute a BIP-340 / BOLT12 tagged hash: `SHA256(SHA256(tag) || SHA256(tag) || msg)`.
pub fn tagged_hash(tag: &[u8], msg: &[u8]) -> [u8; 32] {
    let tag_digest = Sha256::digest(tag);
    let mut hasher = Sha256::new();
    hasher.update(tag_digest);
    hasher.update(tag_digest);
    hasher.update(msg);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Compute a BOLT12 Merkle branch hash `H("LnBranch", min(a, b) || max(a, b))`.
pub fn ln_branch(a: [u8; 32], b: [u8; 32]) -> [u8; 32] {
    let mut buf = [0u8; 64];
    if a <= b {
        buf[..32].copy_from_slice(&a);
        buf[32..].copy_from_slice(&b);
    } else {
        buf[..32].copy_from_slice(&b);
        buf[32..].copy_from_slice(&a);
    }
    tagged_hash(TAG_LN_BRANCH, &buf)
}

/// Largest power of two strictly less than `n` (requires `n >= 2`).
#[inline]
fn largest_power_of_two_lt(n: usize) -> usize {
    debug_assert!(n >= 2);
    1usize << (usize::BITS - 1 - (n - 1).leading_zeros())
}

#[derive(Debug, Clone, Copy)]
struct RawTlvRecord<'a> {
    tlv_type: u64,
    value: &'a [u8],
    /// Full encoded TLV bytes: `BigSize(type) || BigSize(len) || value`.
    raw_bytes: &'a [u8],
}

/// Parse a canonical BOLT12 TLV stream (non-empty, strictly ascending BigSize types).
fn parse_tlv_stream(bytes: &[u8]) -> Result<Vec<RawTlvRecord<'_>>, String> {
    if bytes.is_empty() {
        return Err("Empty BOLT12 TLV stream".to_string());
    }
    let mut pos = 0usize;
    let mut prev_type: Option<u64> = None;
    let mut records = Vec::new();
    while pos < bytes.len() {
        let start = pos;
        let tlv_type =
            read_bigsize(bytes, &mut pos).map_err(|e| format!("Invalid TLV type: {e}"))?;
        if let Some(prev) = prev_type
            && tlv_type <= prev
        {
            return Err("BOLT12 TLV types are not strictly ascending".to_string());
        }
        prev_type = Some(tlv_type);

        let len = read_bigsize(bytes, &mut pos).map_err(|e| format!("Invalid TLV length: {e}"))?;
        let len_usize = usize::try_from(len).map_err(|_| "TLV length overflow".to_string())?;
        let val_start = pos;
        let end = val_start
            .checked_add(len_usize)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| "Truncated BOLT12 TLV value".to_string())?;
        pos = end;

        records.push(RawTlvRecord {
            tlv_type,
            value: &bytes[val_start..end],
            raw_bytes: &bytes[start..end],
        });
    }
    Ok(records)
}

/// Compute the `LnNonce` hash for `tlv_type` given the first signable TLV record's full bytes.
fn compute_ln_nonce(first_signable_tlv_bytes: &[u8], tlv_type: u64) -> [u8; 32] {
    let mut nonce_tag = Vec::with_capacity(TAG_LN_NONCE.len() + first_signable_tlv_bytes.len());
    nonce_tag.extend_from_slice(TAG_LN_NONCE);
    nonce_tag.extend_from_slice(first_signable_tlv_bytes);
    let type_bytes = encode_bigsize(tlv_type);
    tagged_hash(&nonce_tag, &type_bytes)
}

/// Compute the exact BOLT12 Merkle root for an unredacted slice of signable TLV records.
fn compute_bolt12_merkle_root_from_records(records: &[RawTlvRecord<'_>]) -> Result<[u8; 32], String> {
    if records.is_empty() {
        return Err("Cannot compute BOLT12 Merkle root over empty TLV stream".to_string());
    }
    let first_bytes = records[0].raw_bytes;
    let nodes: Vec<[u8; 32]> = records
        .iter()
        .map(|rec| {
            let leaf = tagged_hash(TAG_LN_LEAF, rec.raw_bytes);
            let nonce = compute_ln_nonce(first_bytes, rec.tlv_type);
            ln_branch(leaf, nonce)
        })
        .collect();
    Ok(reduce_complete_merkle_nodes(&nodes))
}

/// Reduce a non-empty slice of complete BOLT12 record hashes using BOLT12's
/// left-heavy power-of-two binary tree.
fn reduce_complete_merkle_nodes(nodes: &[[u8; 32]]) -> [u8; 32] {
    debug_assert!(!nodes.is_empty());
    if nodes.len() == 1 {
        return nodes[0];
    }
    let k = largest_power_of_two_lt(nodes.len());
    let left = reduce_complete_merkle_nodes(&nodes[..k]);
    let right = reduce_complete_merkle_nodes(&nodes[k..]);
    ln_branch(left, right)
}

#[derive(Debug, Clone, Copy)]
enum MerkleSlot {
    Included([u8; 32]),
    Omitted,
}

fn reduce_merkle_slots(
    slots: &[MerkleSlot],
    missing_iter: &mut std::slice::Iter<'_, [u8; 32]>,
) -> Result<[u8; 32], String> {
    if slots.is_empty() {
        return Err("Empty Merkle subtree".to_string());
    }
    if slots.iter().all(|s| matches!(s, MerkleSlot::Omitted)) {
        return missing_iter.next().copied().ok_or_else(|| {
            "Insufficient proof_missing_hashes for omitted Merkle subtrees".to_string()
        });
    }
    if slots.len() == 1 {
        return match slots[0] {
            MerkleSlot::Included(hash) => Ok(hash),
            MerkleSlot::Omitted => unreachable!("handled by all-omitted branch above"),
        };
    }
    let k = largest_power_of_two_lt(slots.len());
    let left = reduce_merkle_slots(&slots[..k], missing_iter)?;
    let right = reduce_merkle_slots(&slots[k..], missing_iter)?;
    Ok(ln_branch(left, right))
}

/// Reconstruct the BOLT12 invoice Merkle root with selective disclosure / omitted TLVs
/// per `lightning/bolts#1346`.
fn reconstruct_invoice_merkle_root(
    included_records: &[RawTlvRecord<'_>],
    omitted_tlvs: &[u64],
    missing_hashes: &[[u8; 32]],
    leaf_hashes: Option<&[[u8; 32]]>,
) -> Result<[u8; 32], String> {
    use bolts1346_constants::{
        is_invoice_signable_tlv, EXPERIMENTAL_TLV_START, SIGNATURE_TLV_START, TLV_INVREQ_METADATA,
    };

    if included_records.is_empty() {
        return Err("Payer proof contains no signable invoice TLVs".to_string());
    }

    let has_type_zero = included_records[0].tlv_type == TLV_INVREQ_METADATA;
    let included_types: HashSet<u64> = included_records.iter().map(|r| r.tlv_type).collect();

    // Validate `proof_omitted_tlvs`:
    // - Type 0 (`invreq_metadata`) is the implied first omitted position and MUST NOT appear here.
    // - Must be strictly ascending, disjoint from `included_types`, and inside valid signable ranges.
    // - Must satisfy the minimal renumbering invariant.
    let mut prev_omitted: Option<u64> = if has_type_zero {
        None
    } else {
        Some(TLV_INVREQ_METADATA)
    };
    let mut prev_explicit: Option<u64> = None;
    for &m in omitted_tlvs {
        if m == TLV_INVREQ_METADATA {
            return Err(
                "Type 0 (invreq_metadata) is implied omitted and must not appear in proof_omitted_tlvs"
                    .to_string(),
            );
        }
        if !is_invoice_signable_tlv(m) {
            return Err(format!(
                "Omitted TLV type {m} falls outside valid signable BOLT12 TLV ranges"
            ));
        }
        if let Some(prev) = prev_explicit
            && m <= prev
        {
            return Err("proof_omitted_tlvs must be strictly ascending without duplicates".to_string());
        }
        if included_types.contains(&m) {
            return Err(format!(
                "Omitted TLV type {m} collides with an included TLV type"
            ));
        }

        let prev_slot = m.saturating_sub(1);
        let minimal_after_included = included_types.contains(&prev_slot);
        let minimal_after_prev_omitted = prev_omitted == Some(prev_slot);
        let minimal_experimental_boundary = m == EXPERIMENTAL_TLV_START
            && (prev_omitted == Some(SIGNATURE_TLV_START - 1)
                || included_types.contains(&(SIGNATURE_TLV_START - 1)));
        if !minimal_after_included && !minimal_after_prev_omitted && !minimal_experimental_boundary
        {
            return Err(format!(
                "Non-minimal omitted TLV renumbering at type {m} (previous omitted: {prev_omitted:?})"
            ));
        }

        prev_omitted = Some(m);
        prev_explicit = Some(m);
    }

    // Build per-record Merkle node hash `LnBranch(LnLeaf(record), nonce)`.
    let included_nodes: Vec<(u64, [u8; 32])> = if !has_type_zero {
        let nonces = leaf_hashes.ok_or_else(|| {
            "Missing proof_leaf_hashes when invreq_metadata (TLV 0) is omitted".to_string()
        })?;
        if nonces.len() != included_records.len() {
            return Err(format!(
                "proof_leaf_hashes length ({}) does not match included signable TLV count ({})",
                nonces.len(),
                included_records.len()
            ));
        }
        included_records
            .iter()
            .zip(nonces.iter())
            .map(|(rec, nonce)| {
                let leaf = tagged_hash(TAG_LN_LEAF, rec.raw_bytes);
                (rec.tlv_type, ln_branch(leaf, *nonce))
            })
            .collect()
    } else {
        let first_bytes = included_records[0].raw_bytes;
        if let Some(nonces) = leaf_hashes
            && nonces.len() != included_records.len()
        {
            return Err(format!(
                "proof_leaf_hashes length ({}) does not match included signable TLV count ({})",
                nonces.len(),
                included_records.len()
            ));
        }
        let mut out = Vec::with_capacity(included_records.len());
        for (idx, rec) in included_records.iter().enumerate() {
            let leaf = tagged_hash(TAG_LN_LEAF, rec.raw_bytes);
            let nonce = compute_ln_nonce(first_bytes, rec.tlv_type);
            if let Some(nonces) = leaf_hashes
                && nonces[idx] != nonce
            {
                return Err(format!(
                    "proof_leaf_hashes[{idx}] does not match computed LnNonce for TLV {}",
                    rec.tlv_type
                ));
            }
            out.push((rec.tlv_type, ln_branch(leaf, nonce)));
        }
        out
    };

    // Merge included nodes and omitted positions in strictly ascending TLV order.
    let mut full_omitted: Vec<u64> = Vec::with_capacity(omitted_tlvs.len() + usize::from(!has_type_zero));
    if !has_type_zero {
        full_omitted.push(TLV_INVREQ_METADATA);
    }
    full_omitted.extend_from_slice(omitted_tlvs);

    let mut slots: Vec<MerkleSlot> = Vec::with_capacity(included_nodes.len() + full_omitted.len());
    let mut inc_idx = 0usize;
    let mut omit_idx = 0usize;
    while inc_idx < included_nodes.len() || omit_idx < full_omitted.len() {
        match (included_nodes.get(inc_idx), full_omitted.get(omit_idx)) {
            (Some(&(inc_t, hash)), Some(&omit_t)) => {
                if inc_t < omit_t {
                    slots.push(MerkleSlot::Included(hash));
                    inc_idx += 1;
                } else {
                    slots.push(MerkleSlot::Omitted);
                    omit_idx += 1;
                }
            }
            (Some(&(_, hash)), None) => {
                slots.push(MerkleSlot::Included(hash));
                inc_idx += 1;
            }
            (None, Some(_)) => {
                slots.push(MerkleSlot::Omitted);
                omit_idx += 1;
            }
            (None, None) => break,
        }
    }

    let mut missing_iter = missing_hashes.iter();
    let root = reduce_merkle_slots(&slots, &mut missing_iter)?;
    if missing_iter.next().is_some() {
        return Err("Unused trailing hashes in proof_missing_hashes".to_string());
    }
    Ok(root)
}

fn parse_hash_array(val: &[u8], field_name: &str) -> Result<Vec<[u8; 32]>, String> {
    if !val.len().is_multiple_of(32) {
        return Err(format!("{field_name} byte length ({}) is not a multiple of 32", val.len()));
    }
    Ok(val.as_chunks::<32>().0.to_vec())
}

fn parse_bigsize_array(val: &[u8], field_name: &str) -> Result<Vec<u64>, String> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < val.len() {
        let v = read_bigsize(val, &mut pos)
            .map_err(|e| format!("Invalid BigSize entry in {field_name}: {e}"))?;
        out.push(v);
    }
    Ok(out)
}

fn verify_bolt12_schnorr(
    compressed_pubkey: &[u8; 33],
    sig_bytes: &[u8; 64],
    tag: &[u8],
    merkle_root: &[u8; 32],
    label: &str,
) -> Result<(), String> {
    let pk = SecpPublicKey::from_byte_array_compressed(compressed_pubkey)
        .map_err(|e| format!("Invalid {label} secp256k1 pubkey: {e}"))?;
    let (xonly, _parity) = pk.x_only_public_key();
    let sig = SchnorrSignature::from_byte_array(*sig_bytes);
    let digest = tagged_hash(tag, merkle_root);
    let secp = Secp256k1::verification_only();
    secp.verify_schnorr(&sig, &digest, &xonly)
        .map_err(|_| format!("{label} BIP-340 Schnorr verification failed"))
}

// ---------------------------------------------------------------------------
// Event Codecs: kind:10058 (Offer List), kind:9737 (Intent), kind:9736 (Zap)
// ---------------------------------------------------------------------------

/// Parsed `kind:10058` BOLT12 Offer List (NIP-B1).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bolt12OfferList {
    /// Validated, case-insensitively deduplicated canonical lowercase `lno1…` offers.
    pub offers: Vec<String>,
}

impl Bolt12OfferList {
    /// Parse `["offer", "lno1..."]` tags from a `kind:10058` event, validating
    /// each offer for Bitcoin mainnet and deduplicating case-insensitively.
    pub fn from_event(event: &Event) -> Self {
        if event.kind != Kind::Custom(KIND_BOLT12_OFFER_LIST) {
            return Self::default();
        }
        Self::from_tags(event.tags.as_slice())
    }

    /// Parse `["offer", "lno1..."]` tags from a slice of Nostr tags.
    pub fn from_tags(tags: &[Tag]) -> Self {
        let mut seen = HashSet::new();
        let mut offers = Vec::new();
        for tag in tags {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) != Some("offer") {
                continue;
            }
            let Some(raw) = slice.get(1) else {
                continue;
            };
            if let Ok(canon) = bolt12::canonicalize_mainnet_bolt12_offer(raw)
                && seen.insert(canon.clone())
            {
                offers.push(canon);
            }
        }
        Self { offers }
    }
}

/// Parse a `kind:10058` event into a [`Bolt12OfferList`].
pub fn parse_bolt12_offer_list(event: &Event) -> Bolt12OfferList {
    Bolt12OfferList::from_event(event)
}

/// Build `kind:10058` tags for `offers` while losslessly preserving any unknown
/// (non-`"offer"`) tags from `existing_tags`.
pub fn build_bolt12_offer_list_tags(
    offers: &[String],
    existing_tags: Option<&[Tag]>,
) -> Result<Vec<Tag>, String> {
    let mut tags: Vec<Tag> = existing_tags
        .map(|existing| {
            existing
                .iter()
                .filter(|t| t.kind() != "offer")
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let mut seen = HashSet::new();
    for raw in offers {
        let canon = bolt12::canonicalize_mainnet_bolt12_offer(raw)
            .map_err(|e| format!("Invalid mainnet BOLT12 offer: {e}"))?;
        if seen.insert(canon.clone()) {
            tags.push(Tag::custom("offer", vec![canon]));
        }
    }
    Ok(tags)
}

/// Build an unsigned `EventBuilder` for `kind:10058`, preserving unknown tags
/// and `content` from `previous` when present.
pub fn build_bolt12_offer_list_event_builder(
    offers: &[String],
    previous: Option<&Event>,
) -> Result<EventBuilder, String> {
    let existing_tags = previous.map(|ev| ev.tags.as_slice());
    let tags = build_bolt12_offer_list_tags(offers, existing_tags)?;
    let content = previous.map(|ev| ev.content.as_str()).unwrap_or("");
    Ok(EventBuilder::new(Kind::Custom(KIND_BOLT12_OFFER_LIST), content).tags(tags))
}

/// Validate a NIP-B1 `zap_id` (`>= 32` characters of strictly lowercase hex, i.e. >= 128 bits entropy).
pub fn is_valid_zap_id(zap_id: &str) -> bool {
    zap_id.len() >= 32
        && zap_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Generate a fresh CSPRNG 16-byte (32-char lowercase hex) `zap_id` for `kind:9737`.
pub fn generate_zap_id() -> Result<String, String> {
    let mut entropy = [0u8; 16];
    getrandom::getrandom(&mut entropy)
        .map_err(|e| format!("Failed to generate NIP-B1 zap_id entropy: {e}"))?;
    Ok(hex::encode(entropy))
}

/// Compute the required `invreq_payer_note` binding a BOLT12 payment to `intent_event_id`.
pub fn expected_payer_note(intent_event_id: &str) -> String {
    format!(
        "{INVREQ_PAYER_NOTE_PREFIX}{}",
        intent_event_id.trim().to_ascii_lowercase()
    )
}

/// Parameters for constructing a NIP-B1 `kind:9737` BOLT12 Zap Intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bolt12ZapIntentParams {
    pub recipient_pubkey: PublicKey,
    pub amount_msats: u64,
    pub offer: String,
    pub zap_id: String,
    pub target_event_id: Option<EventId>,
    pub target_coordinate: Option<Coordinate>,
    pub target_kind: Option<u16>,
    pub comment: String,
    pub relays: Vec<String>,
}

/// Parsed and verified NIP-B1 `kind:9737` BOLT12 Zap Intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bolt12ZapIntent {
    pub event_id: String,
    pub pubkey: String,
    pub recipient_pubkey: String,
    pub amount_msats: u64,
    pub offer: String,
    pub zap_id: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    pub comment: String,
    pub created_at: u64,
}

fn single_tag_value(tags: &[Tag], name: &str) -> Result<Option<String>, String> {
    let mut found: Option<String> = None;
    for tag in tags {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some(name) {
            let val = slice
                .get(1)
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Tag '{name}' is missing its value"))?;
            if found.is_some() {
                return Err(format!("Duplicate '{name}' tag is not allowed"));
            }
            found = Some(val.to_string());
        }
    }
    Ok(found)
}

fn parse_strict_hex_64(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("Invalid 64-char hex {label}"));
    }
    Ok(trimmed.to_ascii_lowercase())
}

impl Bolt12ZapIntent {
    /// Cryptographically verify and parse a `kind:9737` BOLT12 Zap Intent event.
    pub fn parse_and_verify(event: &Event) -> Result<Self, String> {
        if event.kind != Kind::Custom(KIND_BOLT12_ZAP_INTENT) {
            return Err(format!(
                "Expected kind:{KIND_BOLT12_ZAP_INTENT} zap intent, got kind:{}",
                event.kind.as_u16()
            ));
        }
        event
            .verify()
            .map_err(|e| format!("kind:9737 zap intent signature verification failed: {e}"))?;

        let tags = event.tags.as_slice();

        let zap_id = single_tag_value(tags, "zap_id")?
            .ok_or_else(|| "kind:9737 zap intent missing required zap_id tag".to_string())?;
        if !is_valid_zap_id(&zap_id) {
            return Err(
                "kind:9737 zap_id must be at least 32 lowercase hex characters (>= 128 bits)"
                    .to_string(),
            );
        }

        let recipient_raw = single_tag_value(tags, "p")?
            .ok_or_else(|| "kind:9737 zap intent missing required p tag".to_string())?;
        let recipient_pubkey = PublicKey::from_hex(&recipient_raw)
            .map_err(|e| format!("Invalid kind:9737 p tag pubkey: {e}"))?
            .to_hex();

        let amount_raw = single_tag_value(tags, "amount")?
            .ok_or_else(|| "kind:9737 zap intent missing required amount tag".to_string())?;
        let amount_msats = amount_raw
            .parse::<u64>()
            .map_err(|_| "Invalid kind:9737 amount tag".to_string())?;
        if amount_msats == 0 {
            return Err("kind:9737 amount must be greater than zero".to_string());
        }

        let offer_raw = single_tag_value(tags, "offer")?
            .ok_or_else(|| "kind:9737 zap intent missing required offer tag".to_string())?;
        let offer = bolt12::canonicalize_mainnet_bolt12_offer(&offer_raw)
            .map_err(|e| format!("Invalid kind:9737 BOLT12 offer: {e}"))?;

        let target_event_id = match single_tag_value(tags, "e")? {
            Some(raw) => Some(parse_strict_hex_64(&raw, "e tag event id")?),
            None => None,
        };
        let target_coordinate = match single_tag_value(tags, "a")? {
            Some(raw) => {
                let coord = Coordinate::parse(&raw)
                    .map_err(|e| format!("Invalid kind:9737 a tag coordinate: {e}"))?;
                Some(coord.to_string())
            }
            None => None,
        };
        if target_event_id.is_some() && target_coordinate.is_some() {
            return Err(
                "kind:9737 zap intent must not carry both e and a target tags (e XOR a)".to_string(),
            );
        }

        let target_kind = match single_tag_value(tags, "k")? {
            Some(raw) => Some(
                raw.parse::<u16>()
                    .map_err(|_| "Invalid kind:9737 k tag".to_string())?,
            ),
            None => None,
        };

        Ok(Self {
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            recipient_pubkey,
            amount_msats,
            offer,
            zap_id,
            target_event_id,
            target_coordinate,
            target_kind,
            comment: event.content.clone(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Build an unsigned `EventBuilder` for a NIP-B1 `kind:9737` BOLT12 Zap Intent.
pub fn build_bolt12_zap_intent_builder(
    params: &Bolt12ZapIntentParams,
) -> Result<EventBuilder, String> {
    if params.amount_msats == 0 {
        return Err("BOLT12 zap amount_msats must be greater than zero".to_string());
    }
    if !is_valid_zap_id(&params.zap_id) {
        return Err(
            "BOLT12 zap_id must be at least 32 lowercase hex characters (>= 128 bits)".to_string(),
        );
    }
    if params.target_event_id.is_some() && params.target_coordinate.is_some() {
        return Err(
            "BOLT12 zap intent must not specify both e and a targets (e XOR a)".to_string(),
        );
    }
    let canon_offer = bolt12::canonicalize_mainnet_bolt12_offer(&params.offer)
        .map_err(|e| format!("Invalid mainnet BOLT12 offer: {e}"))?;

    let mut tags = vec![
        Tag::public_key(params.recipient_pubkey),
        Tag::custom("amount", vec![params.amount_msats.to_string()]),
        Tag::custom("offer", vec![canon_offer]),
        Tag::custom("zap_id", vec![params.zap_id.clone()]),
    ];
    if let Some(eid) = params.target_event_id {
        tags.push(Tag::event(eid));
    }
    if let Some(ref coord) = params.target_coordinate {
        tags.push(Tag::custom("a", vec![coord.to_string()]));
    }
    if let Some(k) = params.target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    let clean_relays: Vec<String> = params
        .relays
        .iter()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    if !clean_relays.is_empty() {
        tags.push(Tag::custom("relays", clean_relays));
    }

    Ok(EventBuilder::new(Kind::Custom(KIND_BOLT12_ZAP_INTENT), params.comment.clone()).tags(tags))
}

/// Cryptographically verified BOLT12 payer proof (`lnp1…`) fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBolt12Proof {
    pub invreq_payer_id: [u8; 33],
    pub invreq_payer_note: Option<String>,
    pub invoice_created_at: Option<u64>,
    pub invoice_payment_hash: [u8; 32],
    pub payment_hash_hex: String,
    pub proof_preimage: [u8; 32],
    pub preimage_hex: String,
    pub invoice_amount_msat: u64,
    pub invoice_node_id: [u8; 33],
    pub invoice_merkle_root: [u8; 32],
    pub payer_proof_merkle_root: [u8; 32],
    pub has_invoice_paths: bool,
    /// Disclosed BOLT12 offer TLVs (`1..80` and `1_000_000_000..2_000_000_000`)
    /// carried inside the signed invoice as `(tlv_type, full_encoded_tlv_bytes)`.
    pub disclosed_offer_tlvs: Vec<(u64, Vec<u8>)>,
    /// Validated minimally-renumbered `proof_omitted_tlvs` (TLV 249) from the proof.
    pub omitted_tlvs: Vec<u64>,
}

/// Cryptographically verified NIP-B1 `kind:9736` BOLT12 Zap.
///
/// Strict deduplication key is [`Self::payment_hash_hex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBolt12Zap {
    pub event_id: String,
    pub payment_hash_hex: String,
    pub recipient_pubkey: String,
    pub payer_pubkey: Option<String>,
    pub amount_msats: u64,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub comment: String,
    pub offer: String,
    /// Cryptographic binding of `invoice_node_id` to `offer`:
    /// - If `offer.issuer_id == Some(pk)`, requires `invoice_node_id == pk` (even when `offer_paths` is present).
    /// - Else requires `invoice_node_id` in `offer.path_terminal_node_ids` (`last_hop.blinded_node_id`).
    ///
    /// Always `true` on `Ok(...)` because verification fails closed when unbound.
    pub offer_crypto_bound: bool,
    pub created_at: u64,
}

/// Structured representation of a NIP-B1 `kind:9736` BOLT12 Zap event.
pub type Bolt12ZapEvent = VerifiedBolt12Zap;

/// Fail-closed pure-Rust cryptographic verifier for BOLT12 payer proofs (`lnp1…`)
/// and NIP-B1 `kind:9736` BOLT12 Zap events.
pub struct Bolt12ProofVerifier;

impl Bolt12ProofVerifier {
    /// Decode and cryptographically verify an `lnp1…` BOLT12 payer proof.
    pub fn verify_proof(lnp_bech32: &str) -> Result<VerifiedBolt12Proof, String> {
        use bolts1346_constants::*;

        let bytes = decode_bolt12_bech32_with_hrp(lnp_bech32, HRP_PAYER_PROOF)
            .map_err(|e| format!("Invalid lnp1 payer proof bech32: {e}"))?;
        let records = parse_tlv_stream(&bytes)?;

        let mut invreq_payer_id: Option<[u8; 33]> = None;
        let mut invreq_payer_note: Option<String> = None;
        let mut has_invoice_paths = false;
        let mut invoice_created_at: Option<u64> = None;
        let mut invoice_payment_hash: Option<[u8; 32]> = None;
        let mut invoice_amount_msat: Option<u64> = None;
        let mut invoice_node_id: Option<[u8; 33]> = None;
        let mut invoice_signature: Option<[u8; 64]> = None;
        let mut proof_signature: Option<[u8; 64]> = None;
        let mut proof_preimage: Option<[u8; 32]> = None;
        let mut proof_missing_hashes: Vec<[u8; 32]> = Vec::new();
        let mut proof_leaf_hashes: Option<Vec<[u8; 32]>> = None;
        let mut proof_omitted_tlvs: Vec<u64> = Vec::new();
        let mut disclosed_offer_tlvs: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut has_invreq_chain = false;

        let mut invoice_signable: Vec<RawTlvRecord<'_>> = Vec::new();
        let mut payer_proof_signable: Vec<RawTlvRecord<'_>> = Vec::new();

        for rec in &records {
            if is_invoice_signable_tlv(rec.tlv_type) {
                invoice_signable.push(*rec);
            }
            if is_offer_tlv(rec.tlv_type) {
                disclosed_offer_tlvs.push((rec.tlv_type, rec.raw_bytes.to_vec()));
            }
            if is_payer_proof_signable_tlv(rec.tlv_type) {
                payer_proof_signable.push(*rec);
            }
            match rec.tlv_type {
                TLV_INVREQ_METADATA => {
                    // Arbitrary payer metadata bytes (usually omitted in compact proofs).
                }
                TLV_OFFER_CHAINS => {
                    if rec.value.is_empty() || !rec.value.len().is_multiple_of(32) {
                        return Err("Invalid offer_chains (TLV 2) length in BOLT12 proof".to_string());
                    }
                    if !rec
                        .value
                        .as_chunks::<32>()
                        .0
                        .contains(&bolt12::BITCOIN_MAINNET_CHAIN_HASH)
                    {
                        return Err(
                            "BOLT12 proof offer_chains (TLV 2) does not support Bitcoin mainnet"
                                .to_string(),
                        );
                    }
                }
                TLV_INVREQ_CHAIN => {
                    if rec.value.len() != 32
                        || rec.value != bolt12::BITCOIN_MAINNET_CHAIN_HASH.as_slice()
                    {
                        return Err(
                            "BOLT12 proof invreq_chain (TLV 80) is not Bitcoin mainnet".to_string(),
                        );
                    }
                    has_invreq_chain = true;
                }
                TLV_INVREQ_PAYER_ID => {
                    if rec.value.len() != 33 || SecpPublicKey::from_slice(rec.value).is_err() {
                        return Err("Invalid invreq_payer_id compressed pubkey".to_string());
                    }
                    let mut pk = [0u8; 33];
                    pk.copy_from_slice(rec.value);
                    invreq_payer_id = Some(pk);
                }
                TLV_INVREQ_PAYER_NOTE => {
                    let note = std::str::from_utf8(rec.value)
                        .map_err(|_| "Invalid UTF-8 in invreq_payer_note".to_string())?;
                    invreq_payer_note = Some(note.to_string());
                }
                TLV_INVOICE_PATHS => {
                    if rec.value.is_empty() {
                        return Err("Empty invoice_paths TLV".to_string());
                    }
                    has_invoice_paths = true;
                }
                TLV_INVOICE_CREATED_AT => {
                    invoice_created_at = Some(
                        read_tu64(rec.value)
                            .map_err(|e| format!("Invalid invoice_created_at: {e}"))?,
                    );
                }
                TLV_INVOICE_PAYMENT_HASH => {
                    if rec.value.len() != 32 {
                        return Err("Invalid invoice_payment_hash length (expected 32 bytes)".to_string());
                    }
                    let mut h = [0u8; 32];
                    h.copy_from_slice(rec.value);
                    invoice_payment_hash = Some(h);
                }
                TLV_INVOICE_AMOUNT => {
                    let amt = read_tu64(rec.value)
                        .map_err(|e| format!("Invalid invoice_amount: {e}"))?;
                    if amt == 0 {
                        return Err("invoice_amount must be greater than zero".to_string());
                    }
                    invoice_amount_msat = Some(amt);
                }
                TLV_INVOICE_NODE_ID => {
                    if rec.value.len() != 33 || SecpPublicKey::from_slice(rec.value).is_err() {
                        return Err("Invalid invoice_node_id compressed pubkey".to_string());
                    }
                    let mut pk = [0u8; 33];
                    pk.copy_from_slice(rec.value);
                    invoice_node_id = Some(pk);
                }
                TLV_SIGNATURE => {
                    if rec.value.len() != 64 {
                        return Err("Invalid invoice signature length (expected 64 bytes)".to_string());
                    }
                    let mut sig = [0u8; 64];
                    sig.copy_from_slice(rec.value);
                    invoice_signature = Some(sig);
                }
                TLV_PROOF_SIGNATURE => {
                    if rec.value.len() != 64 {
                        return Err("Invalid proof_signature length (expected 64 bytes)".to_string());
                    }
                    let mut sig = [0u8; 64];
                    sig.copy_from_slice(rec.value);
                    proof_signature = Some(sig);
                }
                TLV_PROOF_PREIMAGE => {
                    if rec.value.len() != 32 {
                        return Err("Invalid proof_preimage length (expected 32 bytes)".to_string());
                    }
                    let mut pre = [0u8; 32];
                    pre.copy_from_slice(rec.value);
                    proof_preimage = Some(pre);
                }
                TLV_PROOF_MISSING_HASHES => {
                    proof_missing_hashes = parse_hash_array(rec.value, "proof_missing_hashes")?;
                }
                TLV_PROOF_LEAF_HASHES => {
                    proof_leaf_hashes = Some(parse_hash_array(rec.value, "proof_leaf_hashes")?);
                }
                TLV_PROOF_OMITTED_TLVS => {
                    proof_omitted_tlvs = parse_bigsize_array(rec.value, "proof_omitted_tlvs")?;
                }
                other
                    if (SIGNATURE_TLV_START..=SIGNATURE_TLV_END_INCLUSIVE).contains(&other)
                        && other.is_multiple_of(2) =>
                {
                    return Err(format!("Unknown even signature/proof TLV type {other}"));
                }
                _ => {}
            }
        }

        let invreq_payer_id =
            invreq_payer_id.ok_or_else(|| "Payer proof missing invreq_payer_id (TLV 88)".to_string())?;
        let invoice_payment_hash = invoice_payment_hash
            .ok_or_else(|| "Payer proof missing invoice_payment_hash (TLV 168)".to_string())?;
        let invoice_amount_msat = invoice_amount_msat
            .ok_or_else(|| "Payer proof missing invoice_amount (TLV 170)".to_string())?;
        let invoice_node_id = invoice_node_id
            .ok_or_else(|| "Payer proof missing invoice_node_id (TLV 176)".to_string())?;
        let invoice_signature =
            invoice_signature.ok_or_else(|| "Payer proof missing invoice signature (TLV 240)".to_string())?;
        let proof_signature =
            proof_signature.ok_or_else(|| "Payer proof missing proof_signature (TLV 241)".to_string())?;
        let proof_preimage =
            proof_preimage.ok_or_else(|| "Payer proof missing proof_preimage (TLV 243)".to_string())?;

        // 1. Preimage commitment: SHA256(proof_preimage) == invoice_payment_hash.
        let computed_hash = Sha256::digest(proof_preimage);
        if computed_hash.as_slice() != invoice_payment_hash.as_slice() {
            return Err(
                "SHA256(proof_preimage) does not match invoice_payment_hash".to_string(),
            );
        }

        // 2. Reconstruct the exact BOLT12 invoice Merkle root (including omitted TLVs).
        let invoice_merkle_root = reconstruct_invoice_merkle_root(
            &invoice_signable,
            &proof_omitted_tlvs,
            &proof_missing_hashes,
            proof_leaf_hashes.as_deref(),
        )?;

        // Under `lightning/bolts#1346` minimal renumbering, omitting a non-mainnet
        // `invreq_chain` (TLV 80) places a synthetic omitted slot strictly in
        // `(max_disclosed_offer_tlv_or_0)..88`. Forbid any omitted slot in that
        // gap whenever TLV 80 is not explicitly disclosed as Bitcoin mainnet.
        if !has_invreq_chain {
            let max_offer_tlv_below_80 = disclosed_offer_tlvs
                .iter()
                .map(|(t, _)| *t)
                .filter(|&t| t < TLV_INVREQ_CHAIN)
                .max()
                .unwrap_or(0);
            if proof_omitted_tlvs
                .iter()
                .any(|&m| m > max_offer_tlv_below_80 && m < TLV_INVREQ_PAYER_ID)
            {
                return Err(
                    "BOLT12 proof omits a TLV slot between offer TLVs and invreq_payer_id (TLV 88), which could conceal a non-mainnet invreq_chain (TLV 80)"
                        .to_string(),
                );
            }
        }

        // 3. Verify invoice BIP-340 Schnorr signature against `invoice_node_id`.
        verify_bolt12_schnorr(
            &invoice_node_id,
            &invoice_signature,
            TAG_INVOICE_SIGNATURE,
            &invoice_merkle_root,
            "BOLT12 invoice",
        )?;

        // 4. Compute payer-proof Merkle root over all disclosed invoice TLVs + proof_* fields
        //    and verify `proof_signature` against `invreq_payer_id`.
        let payer_proof_merkle_root =
            compute_bolt12_merkle_root_from_records(&payer_proof_signable)?;
        verify_bolt12_schnorr(
            &invreq_payer_id,
            &proof_signature,
            TAG_PAYER_PROOF_SIGNATURE,
            &payer_proof_merkle_root,
            "BOLT12 payer_proof",
        )?;

        Ok(VerifiedBolt12Proof {
            invreq_payer_id,
            invreq_payer_note,
            invoice_created_at,
            invoice_payment_hash,
            payment_hash_hex: hex::encode(invoice_payment_hash),
            proof_preimage,
            preimage_hex: hex::encode(proof_preimage),
            invoice_amount_msat,
            invoice_node_id,
            invoice_merkle_root,
            payer_proof_merkle_root,
            has_invoice_paths,
            disclosed_offer_tlvs,
            omitted_tlvs: proof_omitted_tlvs,
        })
    }

    /// Cryptographically bind a verified `lnp1…` payer proof to `canonical_offer`:
    /// 1. Decodes `canonical_offer` for Bitcoin mainnet and parses its exact TLV stream.
    /// 2. Requires every offer TLV (`1..80`, `1_000_000_000..2_000_000_000`) to be disclosed
    ///    verbatim inside the signed invoice (`proof.disclosed_offer_tlvs == expected_offer_tlvs`).
    /// 3. Forbids any omitted TLV slot in `1..80` and in `(max_offer_tlv_or_0)..88` (mathematically
    ///    preventing both offer-TLV redaction and concealed non-mainnet `invreq_chain` TLV 80
    ///    under `lightning/bolts#1346` minimal renumbering).
    /// 4. Enforces BOLT12 `invoice_node_id` binding fail-closed:
    ///    - If `offer.issuer_id == Some(pk)`, requires `proof.invoice_node_id == pk`
    ///      (even when `offer_paths` is also present).
    ///    - Otherwise requires `!offer.path_terminal_node_ids.is_empty()` and
    ///      `offer.path_terminal_node_ids.contains(&proof.invoice_node_id)`.
    pub fn verify_proof_bound_to_offer(
        proof: &VerifiedBolt12Proof,
        canonical_offer: &str,
    ) -> Result<(), String> {
        use bolts1346_constants::{is_offer_tlv, TLV_INVREQ_CHAIN, TLV_INVREQ_PAYER_ID};

        let offer_summary = bolt12::decode_mainnet_bolt12_offer(canonical_offer)
            .map_err(|e| format!("Failed to decode mainnet BOLT12 offer: {e}"))?;
        let offer_bytes = decode_bolt12_bech32_with_hrp(canonical_offer, "lno")
            .map_err(|e| format!("Failed to decode BOLT12 offer bech32: {e}"))?;
        let offer_records = parse_tlv_stream(&offer_bytes)?;

        let expected_offer_tlvs: Vec<(u64, Vec<u8>)> = offer_records
            .iter()
            .filter(|rec| is_offer_tlv(rec.tlv_type))
            .map(|rec| (rec.tlv_type, rec.raw_bytes.to_vec()))
            .collect();

        if proof.disclosed_offer_tlvs != expected_offer_tlvs {
            return Err(
                "BOLT12 proof must disclose all intent offer TLVs (1..80, 1e9..2e9) verbatim without alteration or omission"
                    .to_string(),
            );
        }

        let max_offer_tlv_or_0 = expected_offer_tlvs
            .iter()
            .map(|(t, _)| *t)
            .filter(|&t| t < TLV_INVREQ_CHAIN)
            .max()
            .unwrap_or(0);

        // Forbid ANY omitted slot in `1..80` (offer TLV range) or `(max_offer_tlv_or_0)..88`
        // (gap between offer TLVs and `invreq_payer_id` where omitted `invreq_chain` TLV 80
        // would land under minimal renumbering).
        if proof.omitted_tlvs.iter().any(|&m| {
            (1..TLV_INVREQ_CHAIN).contains(&m)
                || (max_offer_tlv_or_0..TLV_INVREQ_PAYER_ID).contains(&m)
        }) {
            return Err(
                "BOLT12 proof contains a forbidden omitted TLV slot in offer/chain range (1..88)"
                    .to_string(),
            );
        }

        let offer_crypto_bound = if let Some(issuer_pk) = offer_summary.issuer_id {
            proof.invoice_node_id == issuer_pk
        } else {
            !offer_summary.path_terminal_node_ids.is_empty()
                && offer_summary
                    .path_terminal_node_ids
                    .contains(&proof.invoice_node_id)
        };
        if !offer_crypto_bound {
            return Err(
                "BOLT12 proof invoice_node_id is not cryptographically bound to offer issuer_id or offer_paths terminal blinded_node_id"
                    .to_string(),
            );
        }

        Ok(())
    }

    /// Fail-closed verification of a NIP-B1 `kind:9736` BOLT12 Zap event.
    pub fn verify_bolt12_zap_event(event: &Event) -> Result<VerifiedBolt12Zap, String> {
        if event.kind != Kind::Custom(KIND_BOLT12_ZAP) {
            return Err(format!(
                "Expected kind:{KIND_BOLT12_ZAP} BOLT12 zap, got kind:{}",
                event.kind.as_u16()
            ));
        }
        event
            .verify()
            .map_err(|e| format!("kind:9736 BOLT12 zap signature verification failed: {e}"))?;

        let tags = event.tags.as_slice();

        let description_json = single_tag_value(tags, "description")?
            .ok_or_else(|| "kind:9736 missing required description tag".to_string())?;
        let intent_event: Event = serde_json::from_str(&description_json)
            .map_err(|e| format!("Invalid kind:9737 JSON in kind:9736 description tag: {e}"))?;
        let intent = Bolt12ZapIntent::parse_and_verify(&intent_event)?;

        let outer_p_raw = single_tag_value(tags, "p")?
            .ok_or_else(|| "kind:9736 missing required p tag".to_string())?;
        let outer_recipient = PublicKey::from_hex(&outer_p_raw)
            .map_err(|e| format!("Invalid kind:9736 p tag pubkey: {e}"))?
            .to_hex();
        if outer_recipient != intent.recipient_pubkey {
            return Err("kind:9736 p tag does not match embedded kind:9737 recipient".to_string());
        }

        let outer_amount_raw = single_tag_value(tags, "amount")?
            .ok_or_else(|| "kind:9736 missing required amount tag".to_string())?;
        let outer_amount_msats = outer_amount_raw
            .parse::<u64>()
            .map_err(|_| "Invalid kind:9736 amount tag".to_string())?;
        if outer_amount_msats != intent.amount_msats {
            return Err("kind:9736 amount tag does not match embedded kind:9737 amount".to_string());
        }

        let outer_offer_raw = single_tag_value(tags, "offer")?
            .ok_or_else(|| "kind:9736 missing required offer tag".to_string())?;
        let outer_offer = bolt12::canonicalize_mainnet_bolt12_offer(&outer_offer_raw)
            .map_err(|e| format!("Invalid kind:9736 BOLT12 offer: {e}"))?;
        if outer_offer != intent.offer {
            return Err("kind:9736 offer tag does not match embedded kind:9737 offer".to_string());
        }

        let outer_e = match single_tag_value(tags, "e")? {
            Some(raw) => Some(parse_strict_hex_64(&raw, "kind:9736 e tag")?),
            None => None,
        };
        let outer_a = match single_tag_value(tags, "a")? {
            Some(raw) => Some(
                Coordinate::parse(&raw)
                    .map_err(|e| format!("Invalid kind:9736 a tag coordinate: {e}"))?
                    .to_string(),
            ),
            None => None,
        };
        if outer_e.is_some() && outer_a.is_some() {
            return Err("kind:9736 must not carry both e and a target tags (e XOR a)".to_string());
        }
        if outer_e != intent.target_event_id || outer_a != intent.target_coordinate {
            return Err(
                "kind:9736 target tags (e/a) do not match embedded kind:9737 intent".to_string(),
            );
        }

        let outer_k = match single_tag_value(tags, "k")? {
            Some(raw) => Some(
                raw.parse::<u16>()
                    .map_err(|_| "Invalid kind:9736 k tag".to_string())?,
            ),
            None => None,
        };
        if outer_k != intent.target_kind {
            return Err("kind:9736 k tag does not match embedded kind:9737 k tag".to_string());
        }

        // Public vs anonymous zap `P` tag consistency.
        let payer_pubkey = match single_tag_value(tags, "P")? {
            Some(raw_p) => {
                let p_upper = PublicKey::from_hex(&raw_p)
                    .map_err(|e| format!("Invalid kind:9736 P tag pubkey: {e}"))?
                    .to_hex();
                if p_upper != intent.pubkey {
                    return Err(
                        "kind:9736 P tag does not match embedded kind:9737 author pubkey"
                            .to_string(),
                    );
                }
                Some(p_upper)
            }
            None => None,
        };

        let proof_raw = single_tag_value(tags, "proof")?
            .ok_or_else(|| "kind:9736 missing required proof (lnp1…) tag".to_string())?;
        let proof = Self::verify_proof(&proof_raw)?;

        // Bind `invreq_payer_note` strictly to `nostr:nipB1:<intent.id>`.
        let expected_note = expected_payer_note(&intent.event_id);
        if proof.invreq_payer_note.as_deref() != Some(expected_note.as_str()) {
            return Err(format!(
                "BOLT12 proof invreq_payer_note does not match expected '{expected_note}'"
            ));
        }

        // Bind settled invoice amount strictly to intent and outer event amount.
        if proof.invoice_amount_msat != intent.amount_msats {
            return Err(format!(
                "BOLT12 proof invoice_amount ({} msat) does not match zap amount ({} msat)",
                proof.invoice_amount_msat, intent.amount_msats
            ));
        }

        // Fail-closed cryptographic binding of the signed invoice to `intent.offer`:
        // verbatim offer TLV disclosure, zero omitted slots in 1..88, mainnet chain,
        // and `invoice_node_id` bound to `offer_issuer_id` or `offer_paths` terminal hop.
        Self::verify_proof_bound_to_offer(&proof, &intent.offer)?;

        Ok(VerifiedBolt12Zap {
            event_id: event.id.to_hex(),
            payment_hash_hex: proof.payment_hash_hex,
            recipient_pubkey: intent.recipient_pubkey,
            payer_pubkey,
            amount_msats: intent.amount_msats,
            target_event_id: intent.target_event_id,
            target_coordinate: intent.target_coordinate,
            comment: intent.comment,
            offer: intent.offer,
            offer_crypto_bound: true,
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Convenience top-level wrapper for [`Bolt12ProofVerifier::verify_bolt12_zap_event`].
pub fn verify_bolt12_zap_event(event: &Event) -> Result<VerifiedBolt12Zap, String> {
    Bolt12ProofVerifier::verify_bolt12_zap_event(event)
}

/// Build an unsigned `EventBuilder` for a NIP-B1 `kind:9736` BOLT12 Zap event.
///
/// Fail-closed: verifies `intent_event` (`kind:9737`), cryptographically verifies
/// `proof_lnp` (`lnp1…`) via [`Bolt12ProofVerifier`], checks `invreq_payer_note`
/// and amount binding, and refuses to construct an unverified `kind:9736` event.
///
/// When `anonymous == false`, attaches `["P", intent_event.pubkey.to_hex()]`.
/// When `anonymous == true`, omits the `P` tag.
pub fn build_bolt12_zap_event_builder(
    intent_event: &Event,
    proof_lnp: &str,
    anonymous: bool,
) -> Result<EventBuilder, String> {
    let intent = Bolt12ZapIntent::parse_and_verify(intent_event)?;
    let proof = Bolt12ProofVerifier::verify_proof(proof_lnp)?;

    let expected_note = expected_payer_note(&intent.event_id);
    if proof.invreq_payer_note.as_deref() != Some(expected_note.as_str()) {
        return Err(format!(
            "Refusing to build kind:9736: proof invreq_payer_note does not match '{expected_note}'"
        ));
    }
    if proof.invoice_amount_msat != intent.amount_msats {
        return Err(format!(
            "Refusing to build kind:9736: proof invoice_amount ({}) != intent amount ({})",
            proof.invoice_amount_msat, intent.amount_msats
        ));
    }
    Bolt12ProofVerifier::verify_proof_bound_to_offer(&proof, &intent.offer)
        .map_err(|e| format!("Refusing to build kind:9736: {e}"))?;

    let proof_bytes =
        decode_bolt12_bech32_with_hrp(proof_lnp, bolts1346_constants::HRP_PAYER_PROOF)
            .map_err(|e| format!("Invalid lnp1 payer proof bech32: {e}"))?;
    let canon_proof =
        bolt12::encode_bolt12_bech32_with_hrp(bolts1346_constants::HRP_PAYER_PROOF, &proof_bytes);
    let intent_json = serde_json::to_string(intent_event)
        .map_err(|e| format!("Failed serializing kind:9737 intent JSON: {e}"))?;
    let mut tags = vec![
        Tag::custom("description", vec![intent_json]),
        Tag::custom("p", vec![intent.recipient_pubkey]),
        Tag::custom("amount", vec![intent.amount_msats.to_string()]),
        Tag::custom("offer", vec![intent.offer]),
        Tag::custom("proof", vec![canon_proof]),
    ];
    if !anonymous {
        tags.push(Tag::custom("P", vec![intent.pubkey]));
    }
    if let Some(eid) = intent.target_event_id {
        tags.push(Tag::custom("e", vec![eid]));
    }
    if let Some(coord) = intent.target_coordinate {
        tags.push(Tag::custom("a", vec![coord]));
    }
    if let Some(k) = intent.target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }

    Ok(EventBuilder::new(Kind::Custom(KIND_BOLT12_ZAP), "").tags(tags))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nips::bolt12::{
        encode_bolt12_bech32_with_hrp, encode_tu64, write_bigsize, BITCOIN_MAINNET_CHAIN_HASH,
    };
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr::types::Timestamp;
    use secp256k1::{Keypair, SecretKey};

    fn make_tlv(tlv_type: u64, value: &[u8]) -> (u64, Vec<u8>) {
        let mut out = Vec::new();
        write_bigsize(tlv_type, &mut out);
        write_bigsize(value.len() as u64, &mut out);
        out.extend_from_slice(value);
        (tlv_type, out)
    }

    fn keypair_from_byte(seed: u8) -> (Keypair, [u8; 33]) {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_byte_array(&[seed; 32]).unwrap();
        let kp = Keypair::from_secret_key(&secp, &sk);
        let pk = SecpPublicKey::from_keypair(&kp).serialize();
        (kp, pk)
    }

    fn build_valid_blinded_path(terminal_pk: [u8; 33]) -> Vec<u8> {
        let (_, intro_pk) = keypair_from_byte(0x51);
        let (_, blinding_pt) = keypair_from_byte(0x52);
        let mut out = Vec::new();
        out.extend_from_slice(&intro_pk);
        out.extend_from_slice(&blinding_pt);
        out.push(1u8); // num_hops = 1
        out.extend_from_slice(&terminal_pk);
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        out
    }

    fn build_offer_tlvs(
        issuer_id: Option<[u8; 33]>,
        blinded_terminal_pk: Option<[u8; 33]>,
        amount_msat: Option<u64>,
        chains: Option<&[u8]>,
    ) -> Vec<(u64, Vec<u8>)> {
        let mut tlvs = Vec::new();
        let chain_bytes = chains.unwrap_or(&BITCOIN_MAINNET_CHAIN_HASH);
        tlvs.push(make_tlv(2, chain_bytes));
        if let Some(msat) = amount_msat {
            tlvs.push(make_tlv(8, &encode_tu64(msat)));
        }
        tlvs.push(make_tlv(10, b"BOLT12 zap offer"));
        if let Some(term_pk) = blinded_terminal_pk {
            let path = build_valid_blinded_path(term_pk);
            tlvs.push(make_tlv(16, &path));
        }
        if let Some(pk) = issuer_id {
            tlvs.push(make_tlv(22, &pk));
        }
        tlvs
    }

    fn build_offer_lno(
        issuer_id: Option<[u8; 33]>,
        with_paths: bool,
        amount_msat: Option<u64>,
    ) -> String {
        let (_, default_term_pk) = keypair_from_byte(0x22);
        let term = with_paths.then_some(default_term_pk);
        let tlvs = build_offer_tlvs(issuer_id, term, amount_msat, None);
        let payload: Vec<u8> = tlvs.into_iter().flat_map(|(_, b)| b).collect();
        encode_bolt12_bech32_with_hrp("lno", &payload)
    }

    fn build_offer_lno_from_tlvs(tlvs: &[(u64, Vec<u8>)]) -> String {
        let payload: Vec<u8> = tlvs.iter().flat_map(|(_, b)| b.iter().copied()).collect();
        encode_bolt12_bech32_with_hrp("lno", &payload)
    }

    /// Collect the exact pre-order `proof_missing_hashes` needed to verify omitted subtrees.
    fn collect_missing_subtree_hashes(
        all_nodes: &[[u8; 32]],
        is_omitted: &[bool],
        out: &mut Vec<[u8; 32]>,
    ) -> [u8; 32] {
        debug_assert_eq!(all_nodes.len(), is_omitted.len());
        if is_omitted.iter().all(|&o| o) {
            let h = reduce_complete_merkle_nodes(all_nodes);
            out.push(h);
            return h;
        }
        if all_nodes.len() == 1 {
            return all_nodes[0];
        }
        let k = largest_power_of_two_lt(all_nodes.len());
        let left = collect_missing_subtree_hashes(&all_nodes[..k], &is_omitted[..k], out);
        let right = collect_missing_subtree_hashes(&all_nodes[k..], &is_omitted[k..], out);
        ln_branch(left, right)
    }

    struct SyntheticProofConfig {
        payer_seed: u8,
        payee_seed: u8,
        payer_note: String,
        amount_msat: u64,
        preimage: [u8; 32],
        /// Offer TLVs (`1..80`, `1e9..2e9`) disclosed verbatim in the signed invoice.
        offer_tlvs: Vec<(u64, Vec<u8>)>,
        /// Optional explicit `invreq_chain` (TLV 80): `(chain_bytes, omit_in_proof)`.
        invreq_chain: Option<(Vec<u8>, bool)>,
        /// Optional override for `proof_omitted_tlvs` (defaults to minimally renumbered omitted list).
        override_omitted_tlvs: Option<Vec<u64>>,
        /// Optional extra omitted invoice TLV before `invreq_payer_id` (simulates omitted offer TLV).
        include_omitted_offer_tlv: bool,
        /// Optional extra omitted invoice TLV between `invreq_payer_note` and `invoice_payment_hash`.
        include_omitted_mid_tlv: bool,
        /// Optional tampering of preimage written into TLV 243.
        tamper_preimage: bool,
        /// Optional tampering of invoice signature (TLV 240).
        tamper_invoice_sig: bool,
        /// Optional tampering of proof signature (TLV 241).
        tamper_proof_sig: bool,
        /// Append one extra trailing hash to `proof_missing_hashes`.
        append_extra_missing_hash: bool,
    }

    impl Default for SyntheticProofConfig {
        fn default() -> Self {
            let (_, payee_pk) = keypair_from_byte(0x22);
            Self {
                payer_seed: 0x11,
                payee_seed: 0x22,
                payer_note: "nostr:nipB1:0000000000000000000000000000000000000000000000000000000000000000"
                    .to_string(),
                amount_msat: 21_000,
                preimage: [0x42; 32],
                offer_tlvs: build_offer_tlvs(Some(payee_pk), None, None, None),
                invreq_chain: None,
                override_omitted_tlvs: None,
                include_omitted_offer_tlv: false,
                include_omitted_mid_tlv: true,
                tamper_preimage: false,
                tamper_invoice_sig: false,
                tamper_proof_sig: false,
                append_extra_missing_hash: false,
            }
        }
    }

    /// Build a synthetic self-signed `lnp1…` BOLT12 payer proof using real BOLT12 Merkle
    /// trees and real BIP-340 Schnorr signatures.
    fn build_synthetic_lnp1(cfg: &SyntheticProofConfig) -> String {
        use bolts1346_constants::*;

        let secp = Secp256k1::new();
        let (payer_kp, payer_pk) = keypair_from_byte(cfg.payer_seed);
        let (payee_kp, payee_pk) = keypair_from_byte(cfg.payee_seed);

        let payment_hash: [u8; 32] = Sha256::digest(cfg.preimage).into();

        // Full original invoice TLVs: (tlv_type, encoded_bytes, omit_in_proof)
        let mut full_tlvs: Vec<(u64, Vec<u8>, bool)> = Vec::new();
        // TLV 0: invreq_metadata (always omitted in compact proofs)
        let (t0, b0) = make_tlv(TLV_INVREQ_METADATA, &[0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04]);
        full_tlvs.push((t0, b0, true));
        for (t, raw) in &cfg.offer_tlvs {
            full_tlvs.push((*t, raw.clone(), false));
        }
        if cfg.include_omitted_offer_tlv {
            // Omitted offer TLV (e.g., TLV 18 `offer_issuer` -> minimally renumbers into 1..80).
            let (t, b) = make_tlv(18, b"hidden issuer");
            full_tlvs.push((t, b, true));
        }
        if let Some((ref chain_bytes, omit_chain)) = cfg.invreq_chain {
            let (t80, b80) = make_tlv(TLV_INVREQ_CHAIN, chain_bytes);
            full_tlvs.push((t80, b80, omit_chain));
        }
        let (t88, b88) = make_tlv(TLV_INVREQ_PAYER_ID, &payer_pk);
        full_tlvs.push((t88, b88, false));
        let (t89, b89) = make_tlv(TLV_INVREQ_PAYER_NOTE, cfg.payer_note.as_bytes());
        full_tlvs.push((t89, b89, false));
        if cfg.include_omitted_mid_tlv {
            // TLV 160: invoice_paths (omitted -> minimally renumbers to 90, since 89 is included)
            let (t, b) = make_tlv(TLV_INVOICE_PATHS, &[0x77; 40]);
            full_tlvs.push((t, b, true));
        }
        let (t164, b164) = make_tlv(TLV_INVOICE_CREATED_AT, &encode_tu64(1_700_000_000));
        full_tlvs.push((t164, b164, false));
        let (t168, b168) = make_tlv(TLV_INVOICE_PAYMENT_HASH, &payment_hash);
        full_tlvs.push((t168, b168, false));
        let (t170, b170) = make_tlv(TLV_INVOICE_AMOUNT, &encode_tu64(cfg.amount_msat));
        full_tlvs.push((t170, b170, false));
        let (t176, b176) = make_tlv(TLV_INVOICE_NODE_ID, &payee_pk);
        full_tlvs.push((t176, b176, false));
        full_tlvs.sort_by_key(|(t, _, _)| *t);

        // Compute full invoice Merkle leaves + nonces using real TLV 0 bytes.
        let first_tlv_bytes = &full_tlvs[0].1;
        let mut all_nodes = Vec::with_capacity(full_tlvs.len());
        let mut is_omitted = Vec::with_capacity(full_tlvs.len());
        let mut leaf_hashes_bytes = Vec::new();
        for (tlv_type, raw, omit) in &full_tlvs {
            let leaf = tagged_hash(TAG_LN_LEAF, raw);
            let nonce = compute_ln_nonce(first_tlv_bytes, *tlv_type);
            all_nodes.push(ln_branch(leaf, nonce));
            is_omitted.push(*omit);
            if !omit {
                leaf_hashes_bytes.extend_from_slice(&nonce);
            }
        }

        let mut missing_hashes = Vec::new();
        let invoice_merkle_root =
            collect_missing_subtree_hashes(&all_nodes, &is_omitted, &mut missing_hashes);
        if cfg.append_extra_missing_hash {
            missing_hashes.push([0x99; 32]);
        }

        let mut missing_hashes_bytes = Vec::with_capacity(missing_hashes.len() * 32);
        for h in &missing_hashes {
            missing_hashes_bytes.extend_from_slice(h);
        }

        // Compute minimal renumbered `proof_omitted_tlvs` (skipping implied type 0).
        let omitted_tlvs: Vec<u64> = if let Some(ref custom) = cfg.override_omitted_tlvs {
            custom.clone()
        } else {
            let mut res = Vec::new();
            let mut last_slot: u64 = 0; // TLV 0 is implied omitted
            for &(tlv_type, _, omit) in full_tlvs.iter().skip(1) {
                if omit {
                    last_slot += 1;
                    res.push(last_slot);
                } else {
                    last_slot = tlv_type;
                }
            }
            res
        };
        let mut omitted_tlvs_bytes = Vec::new();
        for &m in &omitted_tlvs {
            write_bigsize(m, &mut omitted_tlvs_bytes);
        }

        // Invoice signature (TLV 240) by payee over `tagged_hash("lightninginvoicesignature", invoice_merkle_root)`.
        let inv_digest = tagged_hash(TAG_INVOICE_SIGNATURE, &invoice_merkle_root);
        let mut inv_sig = secp
            .sign_schnorr_no_aux_rand(&inv_digest, &payee_kp)
            .to_byte_array();
        if cfg.tamper_invoice_sig {
            inv_sig[0] ^= 0xff;
        }

        // Assemble payer-proof non-signature TLVs (all disclosed invoice TLVs + proof_* fields)
        // in strictly ascending order to compute `payer_proof_merkle_root`.
        let mut preimage_out = cfg.preimage;
        if cfg.tamper_preimage {
            preimage_out[0] ^= 0x01;
        }

        let mut proof_body_tlvs: Vec<(u64, Vec<u8>)> = full_tlvs
            .iter()
            .filter(|(_, _, omit)| !omit)
            .map(|(t, b, _)| (*t, b.clone()))
            .collect();
        proof_body_tlvs.push(make_tlv(TLV_PROOF_PREIMAGE, &preimage_out));
        if !missing_hashes_bytes.is_empty() {
            proof_body_tlvs.push(make_tlv(TLV_PROOF_MISSING_HASHES, &missing_hashes_bytes));
        }
        proof_body_tlvs.push(make_tlv(TLV_PROOF_LEAF_HASHES, &leaf_hashes_bytes));
        if !omitted_tlvs_bytes.is_empty() {
            proof_body_tlvs.push(make_tlv(TLV_PROOF_OMITTED_TLVS, &omitted_tlvs_bytes));
        }
        proof_body_tlvs.sort_by_key(|(t, _)| *t);

        let raw_body_stream: Vec<u8> = proof_body_tlvs
            .iter()
            .flat_map(|(_, b)| b.iter().copied())
            .collect();
        let parsed_body = parse_tlv_stream(&raw_body_stream).unwrap();
        let payer_proof_root = compute_bolt12_merkle_root_from_records(&parsed_body).unwrap();

        let proof_digest = tagged_hash(TAG_PAYER_PROOF_SIGNATURE, &payer_proof_root);
        let mut proof_sig = secp
            .sign_schnorr_no_aux_rand(&proof_digest, &payer_kp)
            .to_byte_array();
        if cfg.tamper_proof_sig {
            proof_sig[0] ^= 0xff;
        }

        // Assemble final `lnp1…` TLV stream in strictly ascending order.
        let mut final_tlvs = proof_body_tlvs;
        final_tlvs.push(make_tlv(TLV_SIGNATURE, &inv_sig));
        final_tlvs.push(make_tlv(TLV_PROOF_SIGNATURE, &proof_sig));
        final_tlvs.sort_by_key(|(t, _)| *t);

        let final_bytes: Vec<u8> = final_tlvs
            .into_iter()
            .flat_map(|(_, b)| b.into_iter())
            .collect();
        encode_bolt12_bech32_with_hrp(HRP_PAYER_PROOF, &final_bytes)
    }

    #[test]
    fn bolt12_merkle_root_matches_official_bolt12_test_vectors() {
        // Official BOLT 12 §Signature Calculation Merkle test vectors.
        let vec1 = hex::decode("010203e8").unwrap();
        let root1 = compute_bolt12_merkle_root_from_records(&parse_tlv_stream(&vec1).unwrap()).unwrap();
        assert_eq!(
            hex::encode(root1),
            "b013756c8fee86503a0b4abdab4cddeb1af5d344ca6fc2fa8b6c08938caa6f93"
        );

        let vec2 = hex::decode("010203e802080000010000020003").unwrap();
        let root2 = compute_bolt12_merkle_root_from_records(&parse_tlv_stream(&vec2).unwrap()).unwrap();
        assert_eq!(
            hex::encode(root2),
            "c3774abbf4815aa54ccaa026bff6581f01f3be5fe814c620a252534f434bc0d1"
        );

        let vec3 = hex::decode(concat!(
            "010203e8",
            "02080000010000020003",
            "03310266e4598d1d3c415f572a8488830b60f7e744ed9235eb0b1ba93283b315c0351800000000000000010000000000000002"
        ))
        .unwrap();
        let root3 = compute_bolt12_merkle_root_from_records(&parse_tlv_stream(&vec3).unwrap()).unwrap();
        assert_eq!(
            hex::encode(root3),
            "ab2e79b1283b0b31e0b035258de23782df6b89a38cfa7237bde69aed1a658c5d"
        );
    }

    #[test]
    fn offer_list_codec_validates_dedups_and_preserves_unknown_tags() {
        let (_, pk) = keypair_from_byte(0x22);
        let offer_a = build_offer_lno(Some(pk), false, None);
        let offer_a_upper = offer_a.to_ascii_uppercase();
        let offer_b = build_offer_lno(Some(pk), true, Some(50_000));

        let existing = vec![
            Tag::custom("alt", vec!["BOLT12 Offer List".to_string()]),
            Tag::custom("offer", vec!["lno1invalid".to_string()]),
            Tag::custom("x-future", vec!["keep-me".to_string()]),
        ];

        let tags = build_bolt12_offer_list_tags(
            &[offer_a.clone(), offer_a_upper, offer_b.clone()],
            Some(&existing),
        )
        .expect("valid offer list tags");

        // Unknown tags preserved verbatim; old offer replaced; duplicate collapsed.
        assert!(tags.iter().any(|t| t.as_slice() == ["alt", "BOLT12 Offer List"]));
        assert!(tags.iter().any(|t| t.as_slice() == ["x-future", "keep-me"]));
        let parsed = Bolt12OfferList::from_tags(&tags);
        assert_eq!(parsed.offers, vec![offer_a, offer_b]);

        // Invalid offer rejected when building.
        assert!(build_bolt12_offer_list_tags(&["lno1notvalid".to_string()], None).is_err());
    }

    #[test]
    fn zap_intent_rejects_both_e_and_a_and_invalid_zap_id() {
        let payer = Keys::generate();
        let recipient = Keys::generate();
        let (_, payee_pk) = keypair_from_byte(0x22);
        let offer = build_offer_lno(Some(payee_pk), false, None);
        let target_eid = EventId::from_byte_array([0xaa; 32]);
        let target_coord = Coordinate::new(Kind::LongFormTextNote, recipient.public_key())
            .identifier("my-article");
        let valid_zap_id = "0123456789abcdef0123456789abcdef".to_string();

        // Both `e` and `a` rejected by builder and parser.
        let both_params = Bolt12ZapIntentParams {
            recipient_pubkey: recipient.public_key(),
            amount_msats: 21_000,
            offer: offer.clone(),
            zap_id: valid_zap_id.clone(),
            target_event_id: Some(target_eid),
            target_coordinate: Some(target_coord.clone()),
            target_kind: Some(1),
            comment: "hi".to_string(),
            relays: vec![],
        };
        assert!(build_bolt12_zap_intent_builder(&both_params).is_err());

        // Manually signed `kind:9737` with both `e` and `a` also rejected by parser.
        let bad_ev = EventBuilder::new(Kind::Custom(KIND_BOLT12_ZAP_INTENT), "hi")
            .tags(vec![
                Tag::public_key(recipient.public_key()),
                Tag::custom("amount", vec!["21000".to_string()]),
                Tag::custom("offer", vec![offer.clone()]),
                Tag::custom("zap_id", vec![valid_zap_id.clone()]),
                Tag::event(target_eid),
                Tag::custom("a", vec![target_coord.to_string()]),
            ])
            .custom_created_at(Timestamp::from(1_700_000_000))
            .finalize(&payer)
            .unwrap();
        assert!(Bolt12ZapIntent::parse_and_verify(&bad_ev).is_err());

        // Short zap_id (< 32 chars) and uppercase hex zap_id rejected.
        for bad_id in ["0123456789abcdef", "0123456789ABCDEF0123456789abcdef", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"] {
            assert!(!is_valid_zap_id(bad_id));
            let mut p = both_params.clone();
            p.target_coordinate = None;
            p.zap_id = bad_id.to_string();
            assert!(build_bolt12_zap_intent_builder(&p).is_err());
        }

        // Valid `e`-only, `a`-only, and profile zap (neither `e` nor `a`) all pass.
        for (eid, coord) in [
            (Some(target_eid), None),
            (None, Some(target_coord)),
            (None, None),
        ] {
            let p = Bolt12ZapIntentParams {
                recipient_pubkey: recipient.public_key(),
                amount_msats: 21_000,
                offer: offer.clone(),
                zap_id: generate_zap_id().unwrap(),
                target_event_id: eid,
                target_coordinate: coord,
                target_kind: Some(1),
                comment: "great note".to_string(),
                relays: vec!["wss://relay.example.com".to_string()],
            };
            let ev = build_bolt12_zap_intent_builder(&p)
                .unwrap()
                .custom_created_at(Timestamp::from(1_700_000_000))
                .finalize(&payer)
                .unwrap();
            let parsed = Bolt12ZapIntent::parse_and_verify(&ev).unwrap();
            assert_eq!(parsed.amount_msats, 21_000);
            assert_eq!(parsed.comment, "great note");
        }
    }

    #[test]
    fn synthetic_lnp1_proof_and_kind_9736_full_roundtrip_public_and_anonymous() {
        let payer_nostr = Keys::generate();
        let recipient_nostr = Keys::generate();
        let (_, payee_pk) = keypair_from_byte(0x22);
        let (_, blinded_terminal_pk) = keypair_from_byte(0x33);
        let direct_offer_tlvs = build_offer_tlvs(Some(payee_pk), None, None, None);
        let direct_offer = build_offer_lno_from_tlvs(&direct_offer_tlvs);
        let hybrid_offer_tlvs = build_offer_tlvs(Some(payee_pk), Some(blinded_terminal_pk), None, None);
        let hybrid_offer = build_offer_lno_from_tlvs(&hybrid_offer_tlvs);
        let blinded_only_tlvs = build_offer_tlvs(None, Some(blinded_terminal_pk), None, None);
        let blinded_only_offer = build_offer_lno_from_tlvs(&blinded_only_tlvs);
        let target_eid = EventId::from_byte_array([0x55; 32]);

        // 1. Public zap against direct issuer_id offer -> offer_crypto_bound == true, payer_pubkey == Some(...)
        let intent_ev = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient_nostr.public_key(),
            amount_msats: 21_000,
            offer: direct_offer.clone(),
            zap_id: generate_zap_id().unwrap(),
            target_event_id: Some(target_eid),
            target_coordinate: None,
            target_kind: Some(1),
            comment: "bolt12 zap!".to_string(),
            relays: vec![],
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_001))
        .finalize(&payer_nostr)
        .unwrap();

        let proof_lnp = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: expected_payer_note(&intent_ev.id.to_hex()),
            amount_msat: 21_000,
            offer_tlvs: direct_offer_tlvs,
            ..Default::default()
        });

        let zap_ev = build_bolt12_zap_event_builder(&intent_ev, &proof_lnp, false)
            .expect("builds verified kind:9736")
            .custom_created_at(Timestamp::from(1_700_000_002))
            .finalize(&payer_nostr)
            .unwrap();

        let verified = verify_bolt12_zap_event(&zap_ev).expect("verifies kind:9736");
        assert_eq!(verified.event_id, zap_ev.id.to_hex());
        assert_eq!(
            verified.payment_hash_hex,
            hex::encode(Sha256::digest([0x42u8; 32]))
        );
        assert_eq!(verified.recipient_pubkey, recipient_nostr.public_key().to_hex());
        assert_eq!(
            verified.payer_pubkey.as_deref(),
            Some(payer_nostr.public_key().to_hex().as_str())
        );
        assert_eq!(verified.amount_msats, 21_000);
        assert_eq!(verified.target_event_id, Some(target_eid.to_hex()));
        assert_eq!(verified.target_coordinate, None);
        assert_eq!(verified.comment, "bolt12 zap!");
        assert_eq!(verified.offer, direct_offer);
        assert!(verified.offer_crypto_bound);

        // 2. Hybrid offer (`offer_issuer_id` + `offer_paths`): MUST bind to `offer_issuer_id`,
        //    NOT to the blinded path terminal key!
        let hybrid_intent = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient_nostr.public_key(),
            amount_msats: 30_000,
            offer: hybrid_offer.clone(),
            zap_id: generate_zap_id().unwrap(),
            target_event_id: None,
            target_coordinate: None,
            target_kind: None,
            comment: "hybrid".to_string(),
            relays: vec![],
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_002))
        .finalize(&payer_nostr)
        .unwrap();

        let hybrid_ok_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payee_seed: 0x22, // matches offer.issuer_id
            payer_note: expected_payer_note(&hybrid_intent.id.to_hex()),
            amount_msat: 30_000,
            preimage: [0x61; 32],
            offer_tlvs: hybrid_offer_tlvs.clone(),
            ..Default::default()
        });
        let hybrid_zap = build_bolt12_zap_event_builder(&hybrid_intent, &hybrid_ok_proof, false)
            .expect("hybrid offer signed by issuer_id succeeds")
            .custom_created_at(Timestamp::from(1_700_000_002))
            .finalize(&payer_nostr)
            .unwrap();
        assert!(verify_bolt12_zap_event(&hybrid_zap).expect("verifies hybrid").offer_crypto_bound);

        let hybrid_wrong_signer = build_synthetic_lnp1(&SyntheticProofConfig {
            payee_seed: 0x33, // blinded terminal pk != issuer_id
            payer_note: expected_payer_note(&hybrid_intent.id.to_hex()),
            amount_msat: 30_000,
            preimage: [0x62; 32],
            offer_tlvs: hybrid_offer_tlvs,
            ..Default::default()
        });
        assert!(
            build_bolt12_zap_event_builder(&hybrid_intent, &hybrid_wrong_signer, false).is_err(),
            "hybrid offer MUST fail closed when invoice_node_id != offer.issuer_id"
        );

        // 3. Anonymous zap against blinded-path-only offer (`issuer_id == None`, `offer_paths` present):
        //    succeeds when `invoice_node_id == last_hop.blinded_node_id`, fails closed for any other key!
        let anon_keys = Keys::generate();
        let anon_intent = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient_nostr.public_key(),
            amount_msats: 50_000,
            offer: blinded_only_offer.clone(),
            zap_id: generate_zap_id().unwrap(),
            target_event_id: None,
            target_coordinate: None,
            target_kind: None,
            comment: "anon zap".to_string(),
            relays: vec![],
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_003))
        .finalize(&anon_keys)
        .unwrap();

        let anon_proof_ok = build_synthetic_lnp1(&SyntheticProofConfig {
            payee_seed: 0x33, // matches blinded_terminal_pk
            payer_note: expected_payer_note(&anon_intent.id.to_hex()),
            amount_msat: 50_000,
            preimage: [0x77; 32],
            offer_tlvs: blinded_only_tlvs.clone(),
            ..Default::default()
        });
        let anon_zap_ev = build_bolt12_zap_event_builder(&anon_intent, &anon_proof_ok, true)
            .expect("builds anonymous kind:9736 bound to blinded path terminal hop")
            .custom_created_at(Timestamp::from(1_700_000_004))
            .finalize(&anon_keys)
            .unwrap();

        let verified_anon = verify_bolt12_zap_event(&anon_zap_ev).expect("verifies anon kind:9736");
        assert_eq!(verified_anon.payer_pubkey, None);
        assert!(verified_anon.offer_crypto_bound);
        assert_eq!(verified_anon.amount_msats, 50_000);
        assert_eq!(verified_anon.offer, blinded_only_offer);

        let anon_proof_forged_key = build_synthetic_lnp1(&SyntheticProofConfig {
            payee_seed: 0x44, // unrelated attacker node key
            payer_note: expected_payer_note(&anon_intent.id.to_hex()),
            amount_msat: 50_000,
            preimage: [0x78; 32],
            offer_tlvs: blinded_only_tlvs,
            ..Default::default()
        });
        assert!(
            build_bolt12_zap_event_builder(&anon_intent, &anon_proof_forged_key, true).is_err(),
            "blinded-path-only offer MUST fail closed when invoice_node_id is not a path terminal node id"
        );
    }

    #[test]
    fn verifier_rejects_omission_and_crypto_tampering() {
        // 1. Type 0 in `proof_omitted_tlvs` MUST be rejected.
        let type0_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            override_omitted_tlvs: Some(vec![0, 90]),
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&type0_proof).is_err());

        // 2. Non-minimal renumbering (e.g., 160 instead of 90) MUST be rejected.
        let non_minimal_mid = build_synthetic_lnp1(&SyntheticProofConfig {
            override_omitted_tlvs: Some(vec![160]),
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&non_minimal_mid).is_err());

        // 3. Bad preimage MUST be rejected.
        let bad_preimage = build_synthetic_lnp1(&SyntheticProofConfig {
            tamper_preimage: true,
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&bad_preimage).is_err());

        // 4. Bad invoice signature (TLV 240) MUST be rejected.
        let bad_inv_sig = build_synthetic_lnp1(&SyntheticProofConfig {
            tamper_invoice_sig: true,
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&bad_inv_sig).is_err());

        // 5. Bad payer proof signature (TLV 241) MUST be rejected.
        let bad_proof_sig = build_synthetic_lnp1(&SyntheticProofConfig {
            tamper_proof_sig: true,
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&bad_proof_sig).is_err());

        // 6. Extra trailing unused hash in `proof_missing_hashes` MUST be rejected.
        let extra_missing = build_synthetic_lnp1(&SyntheticProofConfig {
            append_extra_missing_hash: true,
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&extra_missing).is_err());
    }

    #[test]
    fn verifier_enforces_mainnet_chain_tlvs_and_forbids_tlv249_concealment() {
        let payer = Keys::generate();
        let recipient = Keys::generate();
        let (_, payee_pk) = keypair_from_byte(0x22);
        let offer_tlvs = build_offer_tlvs(Some(payee_pk), None, None, None);
        let offer = build_offer_lno_from_tlvs(&offer_tlvs);

        let intent_ev = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient.public_key(),
            amount_msats: 21_000,
            offer: offer.clone(),
            zap_id: generate_zap_id().unwrap(),
            target_event_id: None,
            target_coordinate: None,
            target_kind: None,
            comment: "chain test".to_string(),
            relays: vec![],
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_020))
        .finalize(&payer)
        .unwrap();
        let note = expected_payer_note(&intent_ev.id.to_hex());

        // 1. Explicit mainnet `invreq_chain` (TLV 80) is accepted.
        let explicit_mainnet_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: note.clone(),
            amount_msat: 21_000,
            offer_tlvs: offer_tlvs.clone(),
            invreq_chain: Some((BITCOIN_MAINNET_CHAIN_HASH.to_vec(), false)),
            ..Default::default()
        });
        let mainnet_zap = build_bolt12_zap_event_builder(&intent_ev, &explicit_mainnet_proof, false)
            .expect("explicit mainnet invreq_chain accepted")
            .finalize(&payer)
            .unwrap();
        assert!(verify_bolt12_zap_event(&mainnet_zap).is_ok());

        // 2. Non-mainnet `invreq_chain` (TLV 80) disclosed MUST be rejected.
        let testnet_chain = [0x43u8; 32];
        let testnet_invreq_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: note.clone(),
            amount_msat: 21_000,
            offer_tlvs: offer_tlvs.clone(),
            invreq_chain: Some((testnet_chain.to_vec(), false)),
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&testnet_invreq_proof).is_err());

        // 3. Concealed/omitted non-mainnet `invreq_chain` (TLV 80 omitted -> minimally
        //    renumbers to 23 inside `(max_offer_tlv=22)..88`) MUST be rejected!
        let concealed_testnet_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: note.clone(),
            amount_msat: 21_000,
            offer_tlvs: offer_tlvs.clone(),
            invreq_chain: Some((testnet_chain.to_vec(), true)),
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&concealed_testnet_proof).is_err());

        // 4. Non-mainnet `offer_chains` (TLV 2) inside proof MUST be rejected.
        let testnet_offer_tlvs = build_offer_tlvs(Some(payee_pk), None, None, Some(&testnet_chain));
        let testnet_offer_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: note.clone(),
            amount_msat: 21_000,
            offer_tlvs: testnet_offer_tlvs,
            ..Default::default()
        });
        assert!(Bolt12ProofVerifier::verify_proof(&testnet_offer_proof).is_err());

        // 5. Omitting an offer TLV in `1..80` (even when `invreq_chain` is explicitly mainnet)
        //    MUST fail closed in `verify_proof_bound_to_offer` / `verify_bolt12_zap_event`!
        let omitted_offer_tlv_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: note.clone(),
            amount_msat: 21_000,
            offer_tlvs: offer_tlvs.clone(),
            invreq_chain: Some((BITCOIN_MAINNET_CHAIN_HASH.to_vec(), false)),
            include_omitted_offer_tlv: true,
            ..Default::default()
        });
        assert!(build_bolt12_zap_event_builder(&intent_ev, &omitted_offer_tlv_proof, false).is_err());

        // 6. Disclosing a DIFFERENT offer's TLVs (e.g., different description on same node key)
        //    MUST fail closed (prevents cross-offer substitution)!
        let mut wrong_offer_tlvs = offer_tlvs;
        wrong_offer_tlvs[1] = make_tlv(10, b"different offer description");
        let substituted_offer_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: note,
            amount_msat: 21_000,
            offer_tlvs: wrong_offer_tlvs,
            ..Default::default()
        });
        assert!(build_bolt12_zap_event_builder(&intent_ev, &substituted_offer_proof, false).is_err());
    }

    #[test]
    fn verifier_rejects_mismatched_payer_note_amount_and_outer_p_tag() {
        let payer = Keys::generate();
        let other = Keys::generate();
        let recipient = Keys::generate();
        let (_, payee_pk) = keypair_from_byte(0x22);
        let offer = build_offer_lno(Some(payee_pk), false, None);

        let intent_ev = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient.public_key(),
            amount_msats: 21_000,
            offer: offer.clone(),
            zap_id: generate_zap_id().unwrap(),
            target_event_id: None,
            target_coordinate: None,
            target_kind: None,
            comment: "hi".to_string(),
            relays: vec![],
        })
        .unwrap()
        .custom_created_at(Timestamp::from(1_700_000_010))
        .finalize(&payer)
        .unwrap();

        // Wrong `invreq_payer_note` (points to different intent ID) -> rejected!
        let wrong_note_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: expected_payer_note(&"ff".repeat(32)),
            amount_msat: 21_000,
            ..Default::default()
        });
        assert!(build_bolt12_zap_event_builder(&intent_ev, &wrong_note_proof, false).is_err());

        // Valid proof, but spoofed `P` tag on outer `kind:9736` -> rejected!
        let good_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: expected_payer_note(&intent_ev.id.to_hex()),
            amount_msat: 21_000,
            ..Default::default()
        });
        let spoofed_p = EventBuilder::new(Kind::Custom(KIND_BOLT12_ZAP), "")
            .tags(vec![
                Tag::custom("description", vec![serde_json::to_string(&intent_ev).unwrap()]),
                Tag::custom("p", vec![recipient.public_key().to_hex()]),
                Tag::custom("amount", vec!["21000".to_string()]),
                Tag::custom("offer", vec![offer.clone()]),
                Tag::custom("proof", vec![good_proof.clone()]),
                Tag::custom("P", vec![other.public_key().to_hex()]),
            ])
            .custom_created_at(Timestamp::from(1_700_000_011))
            .finalize(&other)
            .unwrap();
        assert!(verify_bolt12_zap_event(&spoofed_p).is_err());

        // Valid proof for 10_000 msat while intent claims 21_000 msat -> rejected!
        let wrong_amt_proof = build_synthetic_lnp1(&SyntheticProofConfig {
            payer_note: expected_payer_note(&intent_ev.id.to_hex()),
            amount_msat: 10_000,
            ..Default::default()
        });
        assert!(build_bolt12_zap_event_builder(&intent_ev, &wrong_amt_proof, false).is_err());
    }

    #[test]
    fn verifier_accepts_experimental_boundary_omitted_tlv_after_239() {
        // Minimal renumbering rule: `m == 1_000_000_000` is valid when `prev == 239` or `239` is included.
        let (_, pk) = keypair_from_byte(0x33);
        let t239 = make_tlv(239, b"edge").1;
        let t_exp = make_tlv(1_000_000_000, b"exp").1;
        let t0 = make_tlv(0, &[1, 2, 3, 4]).1;
        let t176 = make_tlv(176, &pk).1;
        let mut full_bytes = Vec::new();
        full_bytes.extend_from_slice(&t0);
        full_bytes.extend_from_slice(&t176);
        full_bytes.extend_from_slice(&t239);
        full_bytes.extend_from_slice(&t_exp);
        let parsed = parse_tlv_stream(&full_bytes).unwrap();
        let expected_root = compute_bolt12_merkle_root_from_records(&parsed).unwrap();

        // Omit TLV 0 and TLV 1_000_000_000; include TLV 176 and TLV 239.
        let nodes: Vec<[u8; 32]> = parsed
            .iter()
            .map(|r| ln_branch(tagged_hash(TAG_LN_LEAF, r.raw_bytes), compute_ln_nonce(&t0, r.tlv_type)))
            .collect();
        let nonces = vec![
            compute_ln_nonce(&t0, 176),
            compute_ln_nonce(&t0, 239),
        ];
        let mut missing = Vec::new();
        let _ = collect_missing_subtree_hashes(&nodes, &[true, false, false, true], &mut missing);
        let included = vec![parsed[1], parsed[2]];

        let reconstructed =
            reconstruct_invoice_merkle_root(&included, &[1_000_000_000], &missing, Some(&nonces))
                .expect("accepts experimental boundary after included 239");
        assert_eq!(reconstructed, expected_root);

        // Also valid when `prev == 239` (239 itself is omitted after included 238).
        let t238 = make_tlv(238, b"pre-edge").1;
        let mut full2 = Vec::new();
        full2.extend_from_slice(&t0);
        full2.extend_from_slice(&t238);
        full2.extend_from_slice(&t239);
        full2.extend_from_slice(&t_exp);
        let parsed2 = parse_tlv_stream(&full2).unwrap();
        let expected_root2 = compute_bolt12_merkle_root_from_records(&parsed2).unwrap();
        let nodes2: Vec<[u8; 32]> = parsed2
            .iter()
            .map(|r| ln_branch(tagged_hash(TAG_LN_LEAF, r.raw_bytes), compute_ln_nonce(&t0, r.tlv_type)))
            .collect();
        let nonces2 = vec![compute_ln_nonce(&t0, 238)];
        let mut missing2 = Vec::new();
        let _ = collect_missing_subtree_hashes(&nodes2, &[true, false, true, true], &mut missing2);
        let reconstructed2 = reconstruct_invoice_merkle_root(
            &[parsed2[1]],
            &[239, 1_000_000_000],
            &missing2,
            Some(&nonces2),
        )
        .expect("accepts experimental boundary when prev omitted == 239");
        assert_eq!(reconstructed2, expected_root2);

        // Without 239 included or omitted, 1_000_000_000 is non-minimal and MUST fail!
        assert!(
            reconstruct_invoice_merkle_root(&[parsed[1]], &[1_000_000_000], &missing, Some(&nonces[..1]))
                .is_err()
        );
    }
}
