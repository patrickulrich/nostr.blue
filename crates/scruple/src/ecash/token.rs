//! Zero-network offline `scashA...` (`TokenV1`) decoding, commitment/nullifier
//! computation, P2PK/HTLC lock inspection, and SIP-0002 §3.7 context-binding verification.

use std::collections::HashSet;

#[cfg(test)]
use scruple_cash_core::{compute_context_secret, Hash32};
use scruple_cash_core::{
    compute_commitment, compute_note_id, compute_nullifier, LockDescriptor, TokenV1,
    BEARER_LOCK_HASH,
};
use serde::{Deserialize, Serialize};

use crate::error::{ScrupleError, ScrupleResult};

/// Parsed lock descriptor on a `CompactNote`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecodedLock {
    Bearer,
    P2pk {
        receiver_pk_hex: String,
        locktime: u64,
        refund_pk_hex: String,
        lock_hash_hex: String,
    },
    Htlc {
        htlc_digest_hex: String,
        receiver_pk_hex: String,
        locktime: u64,
        refund_pk_hex: String,
        lock_hash_hex: String,
    },
    HtlcSha256 {
        htlc_digest_hex: String,
        receiver_pk_hex: String,
        locktime: u64,
        refund_pk_hex: String,
        lock_hash_hex: String,
    },
}

/// Offline-inspected note inside a `scashA...` token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedScrupleNote {
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount_grains: u64,
    pub secret_hex: String,
    pub commitment_hex: String,
    pub nullifier_hex: String,
    pub lock_hash_hex: String,
    pub lock: DecodedLock,
}

/// Offline-inspected `scashA...` (`TokenV1`) payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedScrupleToken {
    pub version: u8,
    pub suite_id: u8,
    pub fed_id_hex: String,
    pub gateway_url: String,
    pub memo: String,
    pub total_grains: u64,
    pub notes: Vec<DecodedScrupleNote>,
}

/// Strip optional URI prefixes (`scruple://ecash/`, `scruple:ecash:`, `scash://`, `scash:`, etc.)
/// case-insensitively in a loop via the canonical `nostrblue-protocol` helper.
pub use nostrblue_protocol::scruple_types::strip_token_uri_prefix;

/// Strictly decode and inspect a `scashA...` token offline (verifying prefix,
/// unpadded base64url, trailing 4-byte BLAKE3 checksum, canonical LEB128 varints,
/// lock descriptors, and per-note commitments/nullifiers).
pub fn decode_token_offline(raw: &str) -> ScrupleResult<DecodedScrupleToken> {
    let stripped = strip_token_uri_prefix(raw);
    let token = TokenV1::decode_string(stripped)?;

    let mut total_grains = 0u64;
    let mut notes = Vec::with_capacity(token.notes.len());
    let mut seen_positions = HashSet::with_capacity(token.notes.len());
    let mut seen_secrets = HashSet::with_capacity(token.notes.len());
    let mut seen_commitments = HashSet::with_capacity(token.notes.len());
    let mut seen_nullifiers = HashSet::with_capacity(token.notes.len());
    for cn in &token.notes {
        if !seen_positions.insert((cn.tree_id, cn.leaf_index)) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note position (tree_id, leaf_index) in TokenV1".into(),
            ));
        }
        if !seen_secrets.insert(cn.secret) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note secret in TokenV1".into(),
            ));
        }
        total_grains = total_grains
            .checked_add(cn.amount)
            .ok_or_else(|| ScrupleError::InvalidArgument("token amount overflow".into()))?;
        let (lock, lock_hash) = match &cn.lock_desc {
            Some(bytes) => {
                let parsed = LockDescriptor::from_bytes(bytes)?;
                let lh = parsed.lock_hash();
                let decoded_lock = match parsed {
                    LockDescriptor::P2pk(p) => DecodedLock::P2pk {
                        receiver_pk_hex: hex::encode(p.receiver_pk),
                        locktime: p.locktime,
                        refund_pk_hex: hex::encode(p.refund_pk),
                        lock_hash_hex: hex::encode(lh),
                    },
                    LockDescriptor::Htlc(h) => DecodedLock::Htlc {
                        htlc_digest_hex: hex::encode(h.htlc_digest),
                        receiver_pk_hex: hex::encode(h.receiver_pk),
                        locktime: h.locktime,
                        refund_pk_hex: hex::encode(h.refund_pk),
                        lock_hash_hex: hex::encode(lh),
                    },
                    LockDescriptor::HtlcSha256(h) => DecodedLock::HtlcSha256 {
                        htlc_digest_hex: hex::encode(h.htlc_digest),
                        receiver_pk_hex: hex::encode(h.receiver_pk),
                        locktime: h.locktime,
                        refund_pk_hex: hex::encode(h.refund_pk),
                        lock_hash_hex: hex::encode(lh),
                    },
                };
                (decoded_lock, lh)
            }
            None => (DecodedLock::Bearer, BEARER_LOCK_HASH),
        };
        let note_id = compute_note_id(&cn.secret);
        let cm = compute_commitment(&token.fed_id, cn.tree_id, cn.amount, &lock_hash, &note_id)?;
        let nf = compute_nullifier(&token.fed_id, cn.tree_id, &cm, &cn.secret);
        if !seen_commitments.insert(cm) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note commitment in TokenV1".into(),
            ));
        }
        if !seen_nullifiers.insert(nf) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note nullifier in TokenV1".into(),
            ));
        }
        notes.push(DecodedScrupleNote {
            tree_id: cn.tree_id,
            leaf_index: cn.leaf_index,
            amount_grains: cn.amount,
            secret_hex: hex::encode(cn.secret),
            commitment_hex: hex::encode(cm),
            nullifier_hex: hex::encode(nf),
            lock_hash_hex: hex::encode(lock_hash),
            lock,
        });
    }

    Ok(DecodedScrupleToken {
        version: token.version,
        suite_id: token.suite_id,
        fed_id_hex: hex::encode(token.fed_id),
        gateway_url: token.gateway_url,
        memo: token.memo,
        total_grains,
        notes,
    })
}

/// Verify SIP-0002 §3.7 context-bound attribution for note `note_index`:
/// `BLAKE3("scruple-ecash-context-v1" || context_hash || u32_le(note_index) || salt) == secret`.
#[cfg(test)]
pub fn verify_note_context_binding(
    context_hash: &Hash32,
    note_index: u32,
    salt: &Hash32,
    note_secret: &Hash32,
) -> bool {
    compute_context_secret(context_hash, note_index, salt) == *note_secret
}

#[cfg(test)]
mod tests {
    use super::*;
    use scruple_cash_core::{CompactNote, P2pkLock, SUITE_PQ_STARK_BLAKE3, TOKEN_VERSION_V1};

    #[test]
    fn offline_decode_and_context_binding_roundtrip() {
        let fed_id = [0x11u8; 32];
        let ctx_hash = [0x22u8; 32];
        let salt = [0x33u8; 32];
        let secret = compute_context_secret(&ctx_hash, 0, &salt);
        let receiver_pk = [0x44u8; 83];
        let lock = LockDescriptor::P2pk(P2pkLock {
            receiver_pk,
            locktime: 0,
            refund_pk: [0u8; 83],
        });

        let token = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://scruple.grownostr.org".to_string(),
            memo: "tip".to_string(),
            notes: vec![CompactNote {
                tree_id: 0,
                leaf_index: 42,
                amount: 5_000,
                secret,
                lock_desc: Some(lock.to_bytes()),
            }],
        };
        let encoded = token.encode_string().unwrap();
        assert!(encoded.starts_with("scashA"));

        let decoded = decode_token_offline(&format!("scash:{encoded}")).unwrap();
        assert_eq!(decoded.total_grains, 5_000);
        assert_eq!(decoded.fed_id_hex, hex::encode(fed_id));
        assert_eq!(decoded.notes.len(), 1);
        assert!(verify_note_context_binding(&ctx_hash, 0, &salt, &secret));
        assert!(!verify_note_context_binding(&ctx_hash, 1, &salt, &secret));
    }

    #[test]
    fn offline_decode_supports_htlc_sha256_and_mixed_case_uri_prefixes() {
        use scruple_cash_core::{compute_htlc_sha256_digest, HtlcSha256Lock};

        let fed_id = [0x12u8; 32];
        let preimage = [0x7au8; 32];
        let digest = compute_htlc_sha256_digest(&preimage);
        let lock = LockDescriptor::HtlcSha256(HtlcSha256Lock {
            htlc_digest: digest,
            receiver_pk: [0x55u8; 83],
            locktime: 1_900_000_000,
            refund_pk: [0x66u8; 83],
        });
        let encoded = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://scruple.grownostr.org".to_string(),
            memo: "ln-htlc".to_string(),
            notes: vec![CompactNote {
                tree_id: 0,
                leaf_index: 7,
                amount: 10_000,
                secret: [0x99u8; 32],
                lock_desc: Some(lock.to_bytes()),
            }],
        }
        .encode_string()
        .unwrap();

        let decoded = decode_token_offline(&format!("SCRUPLE://ECASH/SCASH:{encoded}")).unwrap();
        assert_eq!(decoded.total_grains, 10_000);
        match &decoded.notes[0].lock {
            DecodedLock::HtlcSha256 {
                htlc_digest_hex,
                locktime,
                ..
            } => {
                assert_eq!(htlc_digest_hex, &hex::encode(digest));
                assert_eq!(*locktime, 1_900_000_000);
            }
            other => panic!("expected HtlcSha256, got {other:?}"),
        }
    }

    #[test]
    fn offline_decode_rejects_duplicate_notes_positions_and_secrets() {
        let fed_id = [0x21u8; 32];
        let base = CompactNote {
            tree_id: 0,
            leaf_index: 12,
            amount: 50_000,
            secret: [0xabu8; 32],
            lock_desc: None,
        };

        // 1. Exact duplicate CompactNote repeated twice -> rejected (prevents 256x inflation).
        let dup_exact = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://scruple.grownostr.org".to_string(),
            memo: String::new(),
            notes: vec![base.clone(), base.clone()],
        }
        .encode_string()
        .unwrap();
        assert!(decode_token_offline(&dup_exact).is_err());

        // 2. Duplicate (tree_id, leaf_index) with different secrets -> rejected.
        let mut diff_secret = base.clone();
        diff_secret.secret = [0xcdu8; 32];
        let dup_pos = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://scruple.grownostr.org".to_string(),
            memo: String::new(),
            notes: vec![base.clone(), diff_secret],
        }
        .encode_string()
        .unwrap();
        assert!(decode_token_offline(&dup_pos).is_err());

        // 3. Duplicate secret with different leaf_index -> rejected.
        let mut diff_leaf = base.clone();
        diff_leaf.leaf_index = 13;
        let dup_secret = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id,
            gateway_url: "https://scruple.grownostr.org".to_string(),
            memo: String::new(),
            notes: vec![base, diff_leaf],
        }
        .encode_string()
        .unwrap();
        assert!(decode_token_offline(&dup_secret).is_err());
    }
}
