//! SIP-0002 NIST FIPS-204 ML-DSA-65 guardian quorum attestation verification
//! and 1,024-leaf privacy subtree Merkle path reconstruction.

use fips204::ml_dsa_65;
use fips204::traits::{SerDes, Verifier};
use scruple_cash_core::{
    compute_federation_id, compute_mint_quote_attestation_digest_for, epoch_attestation_digest,
    merkle_leaf_hash, merkle_node_hash, validate_bft_quorum_numbers, validate_federation_quorum,
    validate_guardian_descriptors, FederationInfo, GuardianSignature, Hash32, MerklePath,
    MerkleRootResponse, MerkleSubtreeResponse, MintQuote, MintResponse, SwapResponse, TreeState,
    MLDSA65_BFT_CONTEXT, TREE_DEPTH,
};

use crate::error::{ScrupleError, ScrupleResult};

/// Verify a single NIST FIPS-204 ML-DSA-65 guardian signature over `digest`
/// under the SIP-0002 BFT context `b"scruple-ecash-bft-v1"`.
pub fn verify_mldsa65_sig(pk_bytes: &[u8], digest: &[u8], sig_bytes: &[u8]) -> bool {
    let Ok(pk_arr) = <[u8; ml_dsa_65::PK_LEN]>::try_from(pk_bytes) else {
        return false;
    };
    let Ok(sig_arr) = <[u8; ml_dsa_65::SIG_LEN]>::try_from(sig_bytes) else {
        return false;
    };
    let Ok(pk) = ml_dsa_65::PublicKey::try_from_bytes(pk_arr) else {
        return false;
    };
    pk.verify(digest, &sig_arr, MLDSA65_BFT_CONTEXT)
}

/// Strictly validate `FederationInfo`:
/// - `3M > 2N` BFT quorum safety (or 1-of-1 single_node_dev),
/// - guardian descriptor integrity and ML-DSA-65 public key length,
/// - `compute_federation_id(...) == info.federation_id`.
pub fn verify_federation_info(info: &FederationInfo) -> ScrupleResult<()> {
    validate_federation_quorum(
        info.custody.mode,
        info.custody.threshold,
        info.custody.guardians_total,
    )
    .map_err(|e| ScrupleError::InvalidFederation(e.to_string()))?;

    if info.custody.guardians.len() != info.custody.guardians_total as usize {
        return Err(ScrupleError::InvalidFederation(format!(
            "guardian list length {} != guardians_total {}",
            info.custody.guardians.len(),
            info.custody.guardians_total
        )));
    }
    validate_guardian_descriptors(&info.custody.guardians)
        .map_err(|e| ScrupleError::InvalidFederation(e.to_string()))?;

    let computed = compute_federation_id(
        info.custody.threshold,
        info.custody.guardians_total,
        info.suite_id,
        &info.custody.guardians,
    )
    .map_err(|e| ScrupleError::InvalidFederation(e.to_string()))?;
    if computed != info.federation_id {
        return Err(ScrupleError::InvalidFederation(format!(
            "federation_id mismatch: declared {}, computed {}",
            hex::encode(info.federation_id),
            hex::encode(computed)
        )));
    }

    for g in &info.custody.guardians {
        if g.mldsa65_pk.len() != ml_dsa_65::PK_LEN {
            return Err(ScrupleError::InvalidFederation(format!(
                "guardian {} has invalid ML-DSA-65 pubkey length {}",
                g.guardian_id,
                g.mldsa65_pk.len()
            )));
        }
    }

    // Reject active_tree_id appearing inside retired_trees and reject duplicate retired tree IDs.
    let mut seen_retired = std::collections::BTreeSet::new();
    for t in &info.trees.retired_trees {
        if t.tree_id == info.trees.active_tree_id {
            return Err(ScrupleError::InvalidFederation(format!(
                "active_tree_id {} also appears in retired_trees",
                t.tree_id
            )));
        }
        if !seen_retired.insert(t.tree_id) {
            return Err(ScrupleError::InvalidFederation(format!(
                "duplicate retired tree_id {} in FederationInfo",
                t.tree_id
            )));
        }
    }
    Ok(())
}

/// Deterministic BLAKE3 digest over all security-critical fields of [`FederationInfo`]
/// used to verify `>= M` multi-guardian quorum agreement on `GET /v1/info` responses.
pub fn federation_info_quorum_digest(info: &FederationInfo) -> Hash32 {
    federation_info_quorum_digest_with_trees(info, true)
}

/// Deterministic BLAKE3 quorum digest with optional tree-state inclusion (`include_trees = false`
/// supports mid-tree-rotation quorum fallback while still binding custody, vaults, fees, and limits).
///
/// Note: optional rolling-upgrade capability flags (`supported_lock_tags` and
/// `htlc_preimage_disclosure`) are intentionally NOT hashed into this quorum digest so a
/// federation performing a rolling upgrade never splits `/v1/info` quorum; instead,
/// `fetch_quorum_federation_info` evaluates both capabilities post-quorum via `>= M` distinct-voter
/// threshold voting so `< M` Byzantine guardians can never spoof lock support or preimage disclosure.
pub fn federation_info_quorum_digest_with_trees(
    info: &FederationInfo,
    include_trees: bool,
) -> Hash32 {
    let mut h = blake3::Hasher::new();
    h.update(b"scruple-ecash-info-quorum-v2");
    let net_str = info.network.to_string();
    h.update(&(net_str.len() as u32).to_le_bytes());
    h.update(net_str.as_bytes());
    h.update(&info.federation_id);
    h.update(&[info.suite_id]);
    h.update(format!("{:?}", info.status).as_bytes());
    if let Some(ref target) = info.migration_target_fed_id {
        h.update(&[1]);
        h.update(target);
    } else {
        h.update(&[0]);
    }
    match info.migration_deadline_unix {
        Some(dl) => {
            h.update(&[1]);
            h.update(&dl.to_le_bytes());
        }
        None => {
            h.update(&[0]);
        }
    }

    h.update(format!("{:?}", info.custody.mode).as_bytes());
    h.update(&info.custody.threshold.to_le_bytes());
    h.update(&info.custody.guardians_total.to_le_bytes());

    let mut guardians = info.custody.guardians.clone();
    guardians.sort_by_key(|g| g.guardian_id);
    h.update(&(guardians.len() as u32).to_le_bytes());
    for g in &guardians {
        // Bind immutable guardian cryptographic identities only — transport `url`s are mutable
        // per-guardian endpoints and must NOT split `/v1/info` BFT quorum digests.
        h.update(&g.guardian_id.to_le_bytes());
        h.update(&(g.mldsa65_pk.len() as u32).to_le_bytes());
        h.update(&g.mldsa65_pk);
        h.update(&g.cold_master_pk);
        h.update(&g.hot_master_pk);
    }

    let hash_str_slice = |hasher: &mut blake3::Hasher, list: &[String]| {
        hasher.update(&(list.len() as u32).to_le_bytes());
        for s in list {
            let trimmed = s.trim().to_ascii_lowercase();
            hasher.update(&(trimmed.len() as u32).to_le_bytes());
            hasher.update(trimmed.as_bytes());
        }
    };
    hash_str_slice(&mut h, &info.custody.cold_vault_addrs);
    hash_str_slice(&mut h, &info.custody.hot_pool_addrs);
    h.update(&info.custody.hot_pool_cap_grains.to_le_bytes());
    h.update(&info.custody.hot_hourly_rate_limit_grains.to_le_bytes());
    h.update(&info.custody.hot_daily_rate_limit_grains.to_le_bytes());
    h.update(&info.custody.hot_refill_threshold_grains.to_le_bytes());

    if include_trees {
        h.update(&info.trees.active_tree_id.to_le_bytes());
        let mut retired = info.trees.retired_trees.clone();
        retired.sort_by_key(|t| t.tree_id);
        h.update(&(retired.len() as u32).to_le_bytes());
        for t in &retired {
            h.update(&t.tree_id.to_le_bytes());
            h.update(&t.final_root);
            h.update(&t.leaf_count.to_le_bytes());
            h.update(&t.retired_at_epoch.to_le_bytes());
            h.update(&t.sunset_unix.to_le_bytes());
        }
    }

    h.update(&info.fees.swap_fee_grains.to_le_bytes());
    h.update(&info.fees.min_melt_fee_reserve_grains.to_le_bytes());

    h.update(&info.limits.min_mint_grains.to_le_bytes());
    h.update(&info.limits.max_mint_grains.to_le_bytes());
    h.update(&info.limits.min_melt_grains.to_le_bytes());
    h.update(&info.limits.max_melt_grains.to_le_bytes());
    h.update(&(info.limits.max_stark_proof_bytes as u64).to_le_bytes());
    match info.limits.max_total_deposits_grains {
        Some(cap) => {
            h.update(&[1]);
            h.update(&cap.to_le_bytes());
        }
        None => {
            h.update(&[0]);
        }
    }

    h.update(&info.l1_policy.standard_confirmations.to_le_bytes());
    if let Some(fc) = info.l1_policy.fast_confirmations {
        h.update(&[1]);
        h.update(&fc.to_le_bytes());
    } else {
        h.update(&[0]);
    }
    h.update(&info.l1_policy.fast_mint_max_grains.to_le_bytes());
    h.update(&info.l1_policy.melt_batch_interval_secs.to_le_bytes());
    h.update(&info.l1_policy.melt_timeout_secs.to_le_bytes());
    h.update(&info.l1_policy.late_deposit_monitor_secs.to_le_bytes());

    *h.finalize().as_bytes()
}

fn verify_quorum_digest_sigs(
    info: &FederationInfo,
    digest: &Hash32,
    sigs: &[GuardianSignature],
    context_label: &str,
) -> ScrupleResult<()> {
    verify_federation_info(info)?;
    validate_bft_quorum_numbers(info.custody.threshold, info.custody.guardians_total)
        .map_err(|e| ScrupleError::InvalidFederation(e.to_string()))?;

    let max_sigs = info.custody.guardians_total as usize;
    if sigs.len() > max_sigs {
        return Err(ScrupleError::InvalidAttestation(format!(
            "{context_label} guardian signature count {} exceeds guardians_total {max_sigs}",
            sigs.len()
        )));
    }

    let threshold = info.custody.threshold as usize;
    let mut valid_signers = Vec::with_capacity(threshold);
    for s in sigs {
        if valid_signers.contains(&s.guardian_id) {
            continue;
        }
        if let Some(desc) = info
            .custody
            .guardians
            .iter()
            .find(|g| g.guardian_id == s.guardian_id)
            && verify_mldsa65_sig(&desc.mldsa65_pk, digest, &s.signature)
        {
            valid_signers.push(s.guardian_id);
            if valid_signers.len() >= threshold {
                return Ok(());
            }
        }
    }
    Err(ScrupleError::InvalidAttestation(format!(
        "{context_label} has {} valid ML-DSA-65 guardian signatures < threshold {}",
        valid_signers.len(),
        info.custody.threshold
    )))
}

fn check_epoch_monotonicity(
    epoch_id: u64,
    epoch_timestamp: u64,
    min_epoch_id: Option<u64>,
    min_epoch_timestamp: Option<u64>,
) -> ScrupleResult<()> {
    if let Some(min_id) = min_epoch_id
        && epoch_id < min_id
    {
        return Err(ScrupleError::InvalidAttestation(format!(
            "stale epoch_id {epoch_id} < minimum expected {min_id}"
        )));
    }
    if let Some(min_ts) = min_epoch_timestamp
        && epoch_timestamp < min_ts
    {
        return Err(ScrupleError::InvalidAttestation(format!(
            "stale epoch_timestamp {epoch_timestamp} < minimum expected {min_ts}"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn verify_quorum_epoch_attestation(
    info: &FederationInfo,
    epoch_id: u64,
    epoch_timestamp: u64,
    tree_id: u32,
    leaf_count: u32,
    anchor_root: &Hash32,
    sigs: &[GuardianSignature],
    min_epoch_id: Option<u64>,
    min_epoch_timestamp: Option<u64>,
) -> ScrupleResult<()> {
    check_epoch_monotonicity(epoch_id, epoch_timestamp, min_epoch_id, min_epoch_timestamp)?;
    let digest = epoch_attestation_digest(
        &info.federation_id,
        epoch_id,
        epoch_timestamp,
        tree_id,
        leaf_count,
        anchor_root,
    );
    verify_quorum_digest_sigs(info, &digest, sigs, "epoch attestation")
}

pub fn verify_mint_quote_sigs(info: &FederationInfo, quote: &MintQuote) -> ScrupleResult<()> {
    let digest = compute_mint_quote_attestation_digest_for(
        &info.federation_id,
        &quote.quote_id,
        &quote.address,
        quote.amount_grains,
        quote.expiry_unix,
        quote.claim_pubkey.as_ref(),
    );
    verify_quorum_digest_sigs(
        info,
        &digest,
        &quote.guardian_sigs,
        &format!("mint quote {}", quote.quote_id),
    )
}

/// Verify the ML-DSA-65 guardian quorum attestation on `GET /v1/merkle/root/{tree_id}`,
/// strictly enforcing `expected_tree_id` matching, rejecting `TreeState::Pruned` and unknown
/// trees, and enforcing `TreeState::Active` whenever `require_active` is set or `tree_id` is
/// the federation's active tree.
pub fn verify_merkle_root_response(
    info: &FederationInfo,
    resp: &MerkleRootResponse,
    expected_tree_id: Option<u32>,
    require_active: bool,
    min_epoch_id: Option<u64>,
    min_epoch_timestamp: Option<u64>,
) -> ScrupleResult<()> {
    if let Some(tid) = expected_tree_id
        && resp.tree_id != tid
    {
        return Err(ScrupleError::InvalidAttestation(format!(
            "merkle root response tree_id {} != expected {tid}",
            resp.tree_id
        )));
    }
    if resp.state == TreeState::Pruned {
        return Err(ScrupleError::InvalidAttestation(format!(
            "merkle root response for tree {} has Pruned state",
            resp.tree_id
        )));
    }
    if require_active && resp.state != TreeState::Active {
        return Err(ScrupleError::InvalidAttestation(format!(
            "merkle root response for tree {} has non-Active state {:?}",
            resp.tree_id, resp.state
        )));
    }
    if resp.tree_id == info.trees.active_tree_id {
        if resp.state != TreeState::Active {
            return Err(ScrupleError::InvalidAttestation(format!(
                "active tree {} root response has non-Active state {:?}",
                resp.tree_id, resp.state
            )));
        }
    } else if !info
        .trees
        .retired_trees
        .iter()
        .any(|t| t.tree_id == resp.tree_id)
    {
        return Err(ScrupleError::InvalidAttestation(format!(
            "merkle root response references unknown tree_id {}",
            resp.tree_id
        )));
    }
    verify_quorum_epoch_attestation(
        info,
        resp.epoch_id,
        resp.epoch_timestamp,
        resp.tree_id,
        resp.leaf_count,
        &resp.anchor_root,
        &resp.guardian_sigs,
        min_epoch_id,
        min_epoch_timestamp,
    )
}

pub fn verify_mint_response(
    info: &FederationInfo,
    resp: &MintResponse,
    expected_leaf_count: usize,
    expected_quote_id: &str,
    expected_tree_id: u32,
    min_epoch_id: Option<u64>,
    min_epoch_timestamp: Option<u64>,
) -> ScrupleResult<MerkleRootResponse> {
    if expected_leaf_count == 0 {
        return Err(ScrupleError::InvalidResponse(
            "mint response expected_leaf_count must be >= 1".into(),
        ));
    }
    if resp.quote_id != expected_quote_id {
        return Err(ScrupleError::InvalidResponse(format!(
            "mint response quote_id {:?} != expected {:?}",
            resp.quote_id, expected_quote_id
        )));
    }
    if resp.tree_id != expected_tree_id {
        return Err(ScrupleError::InvalidResponse(format!(
            "mint response tree_id {} != expected {expected_tree_id}",
            resp.tree_id
        )));
    }
    if resp.leaf_indices.len() != expected_leaf_count {
        return Err(ScrupleError::InvalidResponse(format!(
            "mint response returned {} leaf_indices, expected {expected_leaf_count}",
            resp.leaf_indices.len()
        )));
    }
    let &last_idx = resp
        .leaf_indices
        .iter()
        .max()
        .ok_or_else(|| ScrupleError::InvalidResponse("mint response contained no leaf_indices".into()))?;
    let leaf_count = last_idx
        .checked_add(1)
        .ok_or_else(|| ScrupleError::InvalidResponse("leaf_count overflow".into()))?;
    verify_quorum_epoch_attestation(
        info,
        resp.epoch_id,
        resp.epoch_timestamp,
        resp.tree_id,
        leaf_count,
        &resp.new_root,
        &resp.guardian_sigs,
        min_epoch_id,
        min_epoch_timestamp,
    )?;
    Ok(MerkleRootResponse {
        tree_id: resp.tree_id,
        state: scruple_cash_core::TreeState::Active,
        leaf_count,
        anchor_root: resp.new_root,
        epoch_id: resp.epoch_id,
        epoch_timestamp: resp.epoch_timestamp,
        guardian_sigs: resp.guardian_sigs.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn verify_swap_response(
    info: &FederationInfo,
    resp: &SwapResponse,
    expected_leaf_count: usize,
    expected_request_id: &str,
    expected_out_tree_id: u32,
    min_epoch_id: Option<u64>,
    min_epoch_timestamp: Option<u64>,
) -> ScrupleResult<MerkleRootResponse> {
    if expected_leaf_count == 0 || resp.leaf_indices.is_empty() {
        return Err(ScrupleError::InvalidResponse(
            "swap response must contain at least one output leaf".into(),
        ));
    }
    if resp.request_id != expected_request_id {
        return Err(ScrupleError::InvalidResponse(format!(
            "swap response request_id {:?} != expected {:?}",
            resp.request_id, expected_request_id
        )));
    }
    if resp.out_tree_id != expected_out_tree_id {
        return Err(ScrupleError::InvalidResponse(format!(
            "swap response out_tree_id {} != expected {expected_out_tree_id}",
            resp.out_tree_id
        )));
    }
    if resp.leaf_indices.len() != expected_leaf_count {
        return Err(ScrupleError::InvalidResponse(format!(
            "swap response returned {} leaf_indices, expected {expected_leaf_count}",
            resp.leaf_indices.len()
        )));
    }
    let &last_idx = resp
        .leaf_indices
        .iter()
        .max()
        .ok_or_else(|| ScrupleError::InvalidResponse("swap response contained no leaf_indices".into()))?;
    let leaf_count = last_idx
        .checked_add(1)
        .ok_or_else(|| ScrupleError::InvalidResponse("leaf_count overflow".into()))?;
    verify_quorum_epoch_attestation(
        info,
        resp.epoch_id,
        resp.epoch_timestamp,
        resp.out_tree_id,
        leaf_count,
        &resp.new_root,
        &resp.guardian_sigs,
        min_epoch_id,
        min_epoch_timestamp,
    )?;
    Ok(MerkleRootResponse {
        tree_id: resp.out_tree_id,
        state: scruple_cash_core::TreeState::Active,
        leaf_count,
        anchor_root: resp.new_root,
        epoch_id: resp.epoch_id,
        epoch_timestamp: resp.epoch_timestamp,
        guardian_sigs: resp.guardian_sigs.clone(),
    })
}

/// Strictly verify a `MerkleSubtreeResponse` against an ML-DSA-65 attested
/// `MerkleRootResponse` and reconstruct the verified depth-28 `MerklePath`
/// for `(leaf_index, expected_cm)`.
pub fn verify_and_extract_subtree_path(
    info: &FederationInfo,
    subtree: &MerkleSubtreeResponse,
    attested_root: &MerkleRootResponse,
    leaf_index: u32,
    expected_cm: &Hash32,
    min_epoch_id: Option<u64>,
    min_epoch_timestamp: Option<u64>,
) -> ScrupleResult<MerklePath> {
    const EXPECTED_BUCKET_HEIGHT: u8 = 10;
    if subtree.bucket_height != EXPECTED_BUCKET_HEIGHT {
        return Err(ScrupleError::InvalidSubtree(format!(
            "non-canonical bucket_height {} != expected {EXPECTED_BUCKET_HEIGHT}",
            subtree.bucket_height
        )));
    }
    let bucket_size = 1u32 << subtree.bucket_height;
    if subtree.leaves.len() != bucket_size as usize {
        return Err(ScrupleError::InvalidSubtree(format!(
            "subtree leaves len {} != bucket_size {bucket_size}",
            subtree.leaves.len()
        )));
    }
    let expected_upper = TREE_DEPTH - subtree.bucket_height as usize;
    if subtree.upper_siblings.len() != expected_upper {
        return Err(ScrupleError::InvalidSubtree(format!(
            "upper_siblings len {} != expected {expected_upper}",
            subtree.upper_siblings.len()
        )));
    }
    let expected_bucket = leaf_index / bucket_size;
    if expected_bucket != subtree.bucket_index {
        return Err(ScrupleError::InvalidSubtree(format!(
            "leaf_index {leaf_index} belongs to bucket {expected_bucket}, not {}",
            subtree.bucket_index
        )));
    }

    let require_active = subtree.tree_id == info.trees.active_tree_id;
    verify_merkle_root_response(
        info,
        attested_root,
        Some(subtree.tree_id),
        require_active,
        min_epoch_id,
        min_epoch_timestamp,
    )?;
    if subtree.tree_id != attested_root.tree_id {
        return Err(ScrupleError::InvalidSubtree(format!(
            "subtree tree_id {} != attested root tree_id {}",
            subtree.tree_id, attested_root.tree_id
        )));
    }
    if attested_root.anchor_root != subtree.anchor_root {
        return Err(ScrupleError::InvalidSubtree(format!(
            "subtree anchor_root {} != attested root {}",
            hex::encode(subtree.anchor_root),
            hex::encode(attested_root.anchor_root)
        )));
    }
    let same_attestation = subtree.epoch_id == attested_root.epoch_id
        && subtree.epoch_timestamp == attested_root.epoch_timestamp
        && subtree.tree_id == attested_root.tree_id
        && subtree.guardian_sigs == attested_root.guardian_sigs;
    if !same_attestation {
        verify_quorum_epoch_attestation(
            info,
            subtree.epoch_id,
            subtree.epoch_timestamp,
            subtree.tree_id,
            attested_root.leaf_count,
            &subtree.anchor_root,
            &subtree.guardian_sigs,
            min_epoch_id,
            min_epoch_timestamp,
        )?;
    }

    let local_idx = (leaf_index % bucket_size) as usize;
    let expected_leaf_hash = merkle_leaf_hash(expected_cm);
    if subtree.leaves[local_idx] != expected_leaf_hash {
        return Err(ScrupleError::InvalidSubtree(format!(
            "leaf {leaf_index} in bucket {} does not match expected note commitment",
            subtree.bucket_index
        )));
    }

    let mut siblings = Vec::with_capacity(TREE_DEPTH);
    let mut level_nodes = subtree.leaves.clone();
    let mut cur_idx = local_idx;
    for _ in 0..subtree.bucket_height {
        siblings.push(level_nodes[cur_idx ^ 1]);
        let half = level_nodes.len() / 2;
        for i in 0..half {
            level_nodes[i] = merkle_node_hash(&level_nodes[2 * i], &level_nodes[2 * i + 1]);
        }
        level_nodes.truncate(half);
        cur_idx >>= 1;
    }
    siblings.extend_from_slice(&subtree.upper_siblings);

    let path = MerklePath { siblings };
    if !path.verify(expected_cm, leaf_index, &subtree.anchor_root) {
        return Err(ScrupleError::InvalidSubtree(
            "reconstructed depth-28 Merkle path does not verify against anchor_root".into(),
        ));
    }
    Ok(path)
}
