//! Unified `ScrupleEngineHost` request dispatcher shared between native in-process
//! execution (`scruple_native`) and the lazy Web Worker WASM sidecar (`crates/scruple-wasm`).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use nostrblue_protocol::scruple_types as proto;
use scruple_cash_core::{
    FederationInfo, FederationStatus, Hash32, MeltSpeed, MeltState, MerkleRootResponse,
    MerkleSubtreeResponse, MintQuote, MintQuoteState, Network, PK_LEN,
};

use crate::bridge::{deposit_l1_to_ecash, withdraw_ecash_to_l1};
use crate::ecash::attest::{
    verify_and_extract_subtree_path, verify_federation_info, verify_merkle_root_response,
};
use crate::ecash::{
    decode_sip0003_sub_seed_token, decode_token_offline, validate_untrusted_gateway_url,
    DecodedLock, EcashNote, EcashTxKind, EcashTxRecord, FederationBalance, GatewayUrlPolicy,
    MaxAmountQuote, OutgoingTokenStatus, ReceiveOutcome, RecoveryOptions, RecoverySummary,
    RestoreSummary, ScrupleEcashEngine, ScruplePayMerchantConnectorRecord, SendResult,
    StoredUnsentTipRecord, TipActivityContext, DEFAULT_RESTORE_GAP_LIMIT,
};
use crate::error::ScrupleError;
use crate::onchain::{
    AddressHistoryEntry, DoubleSpendProofSummary, ElectrumClient, FeeRatePresets, L1BalanceSummary,
    L1FeeEstimate, L1PaymentVerification, MultisigVaultSummary, OnChainSendResult, OutPoint,
    PartialTxInspection, PartialTxOutputInspection, PartialTxSigProgress, PendingBroadcastTx,
    PendingTxStatus, ScrupleOnChainEngine, SpendableUtxo, Transaction, verify_tx_merkle_inclusion,
};
use crate::traits::{ScrupleClock, ScrupleStorage, ScrupleTransport, StarkProverBackend};
use crate::DEFAULT_FEDERATION_URL;

const SUBTREE_BUCKET_SIZE: u32 = 1024;
const MAX_OBSERVER_FEDS: usize = 64;
const MAX_OBSERVER_SUBTREES: usize = 64;

// ============================================================================
// Compile-Time Verified Conversions: nostrblue-scruple <-> nostrblue-protocol
// ============================================================================

fn to_proto_network(n: Network) -> proto::Network {
    match n {
        Network::Mainnet => proto::Network::Mainnet,
        Network::Testnet => proto::Network::Testnet,
        Network::Devnet => proto::Network::Devnet,
    }
}

fn to_proto_fed_status(s: FederationStatus) -> proto::FederationStatus {
    match s {
        FederationStatus::Active => proto::FederationStatus::Active,
        FederationStatus::Migrating => proto::FederationStatus::Migrating,
    }
}

fn to_proto_mint_state(s: MintQuoteState) -> proto::MintQuoteState {
    match s {
        MintQuoteState::Unpaid => proto::MintQuoteState::Unpaid,
        MintQuoteState::SeenMempool => proto::MintQuoteState::SeenMempool,
        MintQuoteState::Paid => proto::MintQuoteState::Paid,
        MintQuoteState::Issued => proto::MintQuoteState::Issued,
        MintQuoteState::Expired => proto::MintQuoteState::Expired,
        MintQuoteState::DoubleSpendDetected => proto::MintQuoteState::DoubleSpendDetected,
    }
}

fn from_proto_melt_speed(s: proto::MeltSpeed) -> MeltSpeed {
    match s {
        proto::MeltSpeed::Batched => MeltSpeed::Batched,
        proto::MeltSpeed::Immediate => MeltSpeed::Immediate,
    }
}

fn to_proto_melt_state(s: MeltState) -> proto::MeltState {
    match s {
        MeltState::Unpaid => proto::MeltState::Unpaid,
        MeltState::Pending => proto::MeltState::Pending,
        MeltState::AwaitingRefill => proto::MeltState::AwaitingRefill,
        MeltState::Broadcast => proto::MeltState::Broadcast,
        MeltState::Confirmed => proto::MeltState::Confirmed,
        MeltState::Refunded => proto::MeltState::Refunded,
        MeltState::Expired => proto::MeltState::Expired,
    }
}

pub fn to_proto_error(e: ScrupleError) -> proto::ScrupleError {
    match e {
        ScrupleError::Transport(m) => proto::ScrupleError::Transport(m),
        ScrupleError::CorsBlocked { url, detail } => proto::ScrupleError::CorsBlocked { url, detail },
        ScrupleError::Api { status, code, detail } => proto::ScrupleError::Api { status, code, detail },
        ScrupleError::MintAuthFailed(m) => proto::ScrupleError::MintAuthFailed(m),
        ScrupleError::LegacyUnboundQuote(m) => proto::ScrupleError::LegacyUnboundQuote(m),
        ScrupleError::InvalidFederation(m) => proto::ScrupleError::InvalidFederation(m),
        ScrupleError::UnknownFederation(m) => proto::ScrupleError::UnknownFederation(m),
        ScrupleError::InvalidAttestation(m) => proto::ScrupleError::InvalidAttestation(m),
        ScrupleError::InvalidSubtree(m) => proto::ScrupleError::InvalidSubtree(m),
        ScrupleError::InsufficientFunds { available, required } => {
            proto::ScrupleError::InsufficientFunds { available, required }
        }
        ScrupleError::DustOutput { amount, dust_floor } => {
            proto::ScrupleError::DustOutput { amount, dust_floor }
        }
        ScrupleError::SoftBalanceCapExceeded { current, incoming, cap } => {
            proto::ScrupleError::SoftBalanceCapExceeded { current, incoming, cap }
        }
        ScrupleError::Crypto(m) => proto::ScrupleError::Crypto(m),
        ScrupleError::Htlc(m) => proto::ScrupleError::Htlc(m),
        ScrupleError::Storage(m) => proto::ScrupleError::Storage(m),
        ScrupleError::Prover(m) => proto::ScrupleError::Prover(m),
        ScrupleError::Electrum { method, code, message } => {
            proto::ScrupleError::Electrum { method, code, message }
        }
        ScrupleError::NetworkMismatch { expected, actual } => {
            proto::ScrupleError::NetworkMismatch { expected, actual }
        }
        ScrupleError::InvalidArgument(m) => proto::ScrupleError::InvalidArgument(m),
        ScrupleError::InvalidResponse(m) => proto::ScrupleError::InvalidResponse(m),
        ScrupleError::OutcomeAmbiguous { detail, recovery_ref } => {
            proto::ScrupleError::OutcomeAmbiguous { detail, recovery_ref }
        }
    }
}

fn to_proto_tx_kind(k: EcashTxKind) -> proto::EcashTxKind {
    match k {
        EcashTxKind::MintDeposit => proto::EcashTxKind::MintDeposit,
        EcashTxKind::Receive => proto::EcashTxKind::Receive,
        EcashTxKind::SendBearer => proto::EcashTxKind::SendBearer,
        EcashTxKind::SendTip => proto::EcashTxKind::SendTip,
        EcashTxKind::MeltWithdraw => proto::EcashTxKind::MeltWithdraw,
        EcashTxKind::TreeMigration => proto::EcashTxKind::TreeMigration,
        EcashTxKind::Consolidation => proto::EcashTxKind::Consolidation,
        EcashTxKind::Reclaim => proto::EcashTxKind::Reclaim,
        EcashTxKind::Restored => proto::EcashTxKind::Restored,
    }
}

fn from_proto_tx_kind(k: proto::EcashTxKind) -> EcashTxKind {
    match k {
        proto::EcashTxKind::MintDeposit => EcashTxKind::MintDeposit,
        proto::EcashTxKind::Receive => EcashTxKind::Receive,
        proto::EcashTxKind::SendBearer => EcashTxKind::SendBearer,
        proto::EcashTxKind::SendTip => EcashTxKind::SendTip,
        proto::EcashTxKind::MeltWithdraw => EcashTxKind::MeltWithdraw,
        proto::EcashTxKind::TreeMigration => EcashTxKind::TreeMigration,
        proto::EcashTxKind::Consolidation => EcashTxKind::Consolidation,
        proto::EcashTxKind::Reclaim => EcashTxKind::Reclaim,
        proto::EcashTxKind::Restored => EcashTxKind::Restored,
    }
}

fn to_proto_tx_record(r: EcashTxRecord) -> proto::EcashTxRecord {
    proto::EcashTxRecord {
        id: r.id,
        kind: to_proto_tx_kind(r.kind),
        fed_id_hex: r.fed_id_hex,
        amount_grains: r.amount_grains,
        fee_grains: r.fee_grains,
        timestamp: r.timestamp,
        memo: r.memo,
        reference: r.reference,
        counterparty_pubkey: r.counterparty_pubkey,
    }
}

fn from_proto_tx_record(r: proto::EcashTxRecord) -> EcashTxRecord {
    EcashTxRecord {
        id: r.id,
        kind: from_proto_tx_kind(r.kind),
        fed_id_hex: r.fed_id_hex,
        amount_grains: r.amount_grains,
        fee_grains: r.fee_grains,
        timestamp: r.timestamp,
        memo: r.memo,
        reference: r.reference,
        counterparty_pubkey: r.counterparty_pubkey,
    }
}

fn to_proto_outgoing_status(s: OutgoingTokenStatus) -> proto::OutgoingTokenStatus {
    match s {
        OutgoingTokenStatus::Unclaimed => proto::OutgoingTokenStatus::Unclaimed,
        OutgoingTokenStatus::Claimed => proto::OutgoingTokenStatus::Claimed,
        OutgoingTokenStatus::Reclaimed => proto::OutgoingTokenStatus::Reclaimed,
    }
}

fn to_proto_max_quote(q: MaxAmountQuote) -> proto::MaxAmountQuote {
    proto::MaxAmountQuote {
        max_grains: q.max_grains,
        estimated_fee_grains: q.estimated_fee_grains,
        requires_consolidation: q.requires_consolidation,
        consolidation_steps: q.consolidation_steps,
    }
}

fn to_proto_fed_balance(b: FederationBalance) -> proto::FederationBalance {
    proto::FederationBalance {
        federation_id: b.federation_id,
        network: to_proto_network(b.network),
        unspent_grains: b.unspent_grains,
        pending_send_grains: b.pending_send_grains,
        pending_melt_grains: b.pending_melt_grains,
        soft_balance_cap_grains: b.soft_balance_cap_grains,
        unspent_note_count: b.unspent_note_count,
        retired_tree_note_count: b.retired_tree_note_count,
        retired_tree_grains: b.retired_tree_grains,
        guardian_urls: b.guardian_urls,
        cors_proxy_url: b.cors_proxy_url,
        swap_fee_grains: b.swap_fee_grains,
        status: to_proto_fed_status(b.status),
        custody_threshold: b.custody_threshold,
        custody_guardians_total: b.custody_guardians_total,
        active_tree_id: b.active_tree_id,
        retired_tree_count: b.retired_tree_count,
        earliest_retired_sunset_unix: b.earliest_retired_sunset_unix,
        min_mint_grains: b.min_mint_grains,
        max_mint_grains: b.max_mint_grains,
        min_melt_grains: b.min_melt_grains,
        max_melt_grains: b.max_melt_grains,
        standard_confirmations: b.standard_confirmations,
        needs_consolidation: b.needs_consolidation,
        max_single_send_grains: b.max_single_send_grains,
    }
}

fn to_proto_note(n: EcashNote) -> proto::EcashNote {
    proto::EcashNote {
        id: n.id,
        fed_id_hex: hex::encode(n.fed_id),
        tree_id: n.tree_id,
        leaf_index: n.leaf_index,
        amount: n.amount,
    }
}

fn to_proto_mint_quote(q: MintQuote) -> proto::MintQuote {
    proto::MintQuote {
        quote_id: q.quote_id,
        address: q.address,
        amount_grains: q.amount_grains,
        credited_grains: q.credited_grains,
        confirmations: q.confirmations,
        required_confirmations: q.required_confirmations,
        state: to_proto_mint_state(q.state),
        expiry_unix: q.expiry_unix,
        monitor_until_unix: q.monitor_until_unix,
        l1_txid: q.l1_txid.map(hex::encode),
    }
}

fn to_proto_send_result(r: SendResult) -> proto::SendResult {
    proto::SendResult {
        token: r.token,
        amount_grains: r.amount_grains,
        fee_grains: r.fee_grains,
        change_grains: r.change_grains,
        fed_id_hex: r.fed_id_hex,
        request_id: r.swap.request_id,
    }
}

fn to_proto_receive_outcome(o: ReceiveOutcome, swap_fee_grains: u64) -> proto::ReceiveOutcome {
    proto::ReceiveOutcome {
        note: to_proto_note(o.note),
        already_claimed_previously: o.already_claimed_previously,
        swap_fee_grains,
        total_received_grains: o.total_received_grains,
        partial_replay_detected: o.partial_replay_detected,
    }
}

fn from_proto_tip_ctx(c: proto::TipActivityContext) -> TipActivityContext {
    TipActivityContext {
        event_id: c.event_id,
        sender_pubkey: c.sender_pubkey,
        comment: c.comment,
        created_at: c.created_at,
    }
}

fn to_proto_recovery(r: RecoverySummary) -> proto::RecoverySummary {
    proto::RecoverySummary {
        recovered_sends: r.recovered_sends.into_iter().map(to_proto_send_result).collect(),
        recovered_mints: r.recovered_mints,
        recovered_mint_amounts: r.recovered_mint_amounts,
        recovered_receives: r.recovered_receives,
        recovered_melts: r.recovered_melts,
        errors: r.errors,
        blocked_mint_failures: r
            .blocked_mint_failures
            .into_iter()
            .map(|(q, f, e)| (q, f, to_proto_error(e)))
            .collect(),
    }
}

fn to_proto_restore(r: RestoreSummary) -> proto::RestoreSummary {
    proto::RestoreSummary {
        federation_id: r.federation_id,
        trees_scanned: r.trees_scanned,
        total_hints_found: r.total_hints_found,
        unspent_notes_restored: r.unspent_notes_restored,
        restored_balance_grains: r.restored_balance_grains,
        next_counters: r.next_counters,
    }
}

fn to_proto_unsent_tip(r: StoredUnsentTipRecord) -> proto::StoredUnsentTipRecord {
    proto::StoredUnsentTipRecord {
        id: r.id,
        recipient_pubkey: r.recipient_pubkey,
        fed_id: r.fed_id,
        amount_grains: r.amount_grains,
        comment: r.comment,
        token: r.token,
        salt_hex: r.salt_hex,
        gateway_url: r.gateway_url,
        locktime: r.locktime,
        anonymous: r.anonymous,
        created_at: r.created_at,
        last_error: r.last_error,
        target_event_id: r.target_event_id,
        target_coordinate: r.target_coordinate,
        target_kind: r.target_kind,
    }
}

fn from_proto_unsent_tip(r: proto::StoredUnsentTipRecord) -> StoredUnsentTipRecord {
    StoredUnsentTipRecord {
        id: r.id,
        recipient_pubkey: r.recipient_pubkey,
        fed_id: r.fed_id,
        amount_grains: r.amount_grains,
        comment: r.comment,
        token: r.token,
        salt_hex: r.salt_hex,
        gateway_url: r.gateway_url,
        locktime: r.locktime,
        anonymous: r.anonymous,
        created_at: r.created_at,
        last_error: r.last_error,
        target_event_id: r.target_event_id,
        target_coordinate: r.target_coordinate,
        target_kind: r.target_kind,
    }
}

fn to_proto_connector(r: ScruplePayMerchantConnectorRecord) -> proto::ScruplePayMerchantConnectorRecord {
    proto::ScruplePayMerchantConnectorRecord {
        base_url: r.base_url,
        store_id: r.store_id,
        api_key: r.api_key,
        store_name: r.store_name,
    }
}

fn from_proto_connector(r: proto::ScruplePayMerchantConnectorRecord) -> ScruplePayMerchantConnectorRecord {
    ScruplePayMerchantConnectorRecord {
        base_url: r.base_url,
        store_id: r.store_id,
        api_key: r.api_key,
        store_name: r.store_name,
    }
}

fn to_proto_outpoint(o: OutPoint) -> proto::OutPoint {
    proto::OutPoint {
        height: o.height,
        tx_index: o.tx_index,
        out_index: o.out_index,
    }
}

fn to_proto_l1_bal(b: L1BalanceSummary) -> proto::L1BalanceSummary {
    proto::L1BalanceSummary {
        confirmed_mature_grains: b.confirmed_mature_grains,
        confirmed_immature_grains: b.confirmed_immature_grains,
        frozen_grains: b.frozen_grains,
        unconfirmed_outgoing_grains: b.unconfirmed_outgoing_grains,
        spendable_grains: b.spendable_grains,
        total_grains: b.total_grains,
        utxo_count: b.utxo_count,
    }
}

fn to_proto_l1_fee(e: L1FeeEstimate) -> proto::L1FeeEstimate {
    proto::L1FeeEstimate {
        fee_grains: e.fee_grains,
        fee_rate_per_byte: e.fee_rate_per_byte,
        estimated_bytes: e.estimated_bytes,
        input_count: e.input_count,
        change_grains: e.change_grains,
        sendable_amount_grains: e.sendable_amount_grains,
        dust_absorbed_grains: e.dust_absorbed_grains,
        skipped_utxo_count: e.skipped_utxo_count,
    }
}

fn to_proto_onchain_send(r: OnChainSendResult) -> proto::OnChainSendResult {
    proto::OnChainSendResult {
        txid: r.txid,
        amount_grains: r.amount_grains,
        fee_grains: r.fee_grains,
        change_grains: r.change_grains,
        raw_tx_hex: r.raw_tx_hex,
    }
}

fn to_proto_utxo(u: SpendableUtxo) -> proto::SpendableUtxo {
    proto::SpendableUtxo {
        outpoint: to_proto_outpoint(u.outpoint),
        txid: u.txid,
        addr_version: u.addr_version,
        addr_hash_hex: u.addr_hash_hex,
        hd_index: u.hd_index,
        amount_grains: u.amount_grains,
        is_coinbase: u.is_coinbase,
        mature: u.mature,
        spent_in_mempool: u.spent_in_mempool,
    }
}

fn to_proto_history(h: AddressHistoryEntry) -> proto::AddressHistoryEntry {
    proto::AddressHistoryEntry {
        txid: h.txid,
        height: h.height,
        timestamp: h.timestamp,
        net_delta_grains: h.net_delta_grains,
        fee_grains: h.fee_grains,
        confirmed: h.confirmed,
    }
}

fn to_proto_dsproof(d: DoubleSpendProofSummary) -> proto::DoubleSpendProofSummary {
    proto::DoubleSpendProofSummary {
        outpoint: to_proto_outpoint(d.outpoint),
        original_txid: d.original_txid,
        conflicting_txid: d.conflicting_txid,
        raw_hex: d.raw_hex,
        affected_addresses: d.affected_addresses,
    }
}

fn to_proto_fee_presets(p: FeeRatePresets) -> proto::FeeRatePresets {
    proto::FeeRatePresets {
        min: p.min,
        normal: p.normal,
        priority: p.priority,
        mempool_txs: p.mempool_txs,
        mempool_bytes: p.mempool_bytes,
    }
}

fn to_proto_pending_status(s: PendingTxStatus) -> proto::PendingTxStatus {
    match s {
        PendingTxStatus::Mempool => proto::PendingTxStatus::Mempool,
        PendingTxStatus::Confirmed => proto::PendingTxStatus::Confirmed,
        PendingTxStatus::Replaced { by_txid } => proto::PendingTxStatus::Replaced { by_txid },
        PendingTxStatus::DroppedReorg => proto::PendingTxStatus::DroppedReorg,
        PendingTxStatus::AbandonedLocally => proto::PendingTxStatus::AbandonedLocally,
    }
}

fn to_proto_pending_tx(p: PendingBroadcastTx) -> proto::PendingBroadcastTx {
    proto::PendingBroadcastTx {
        txid: p.txid,
        raw_tx_hex: p.raw_tx_hex,
        inputs: p.inputs.into_iter().map(to_proto_utxo).collect(),
        change_hd_index: p.change_hd_index,
        change_addr_hash_hex: p.change_addr_hash_hex,
        fee_grains: p.fee_grains,
        created_at_secs: p.created_at_secs,
        missing_mempool_syncs: p.missing_mempool_syncs,
        fast_fluff: p.fast_fluff,
        recipient_addresses: p.recipient_addresses,
        status: to_proto_pending_status(p.status),
    }
}

fn to_proto_l1_verif(v: L1PaymentVerification) -> proto::L1PaymentVerification {
    proto::L1PaymentVerification {
        txid: v.txid,
        paid_grains: v.paid_grains,
        confirmations: v.confirmations,
        confirmed: v.confirmed,
        double_spend_detected: v.double_spend_detected,
        block_height: v.block_height,
        spv_merkle_verified: v.spv_merkle_verified,
    }
}

fn to_proto_vault_summary(v: MultisigVaultSummary) -> proto::MultisigVaultSummary {
    proto::MultisigVaultSummary {
        id: v.id,
        name: v.name,
        threshold: v.threshold,
        total_cosigners: v.total_cosigners,
        pool_size: v.pool_size,
        account: v.account,
        bech32m_address: v.bech32m_address,
        security_code: v.security_code,
        is_local_cosigner: v.is_local_cosigner,
        balance_grains: v.balance_grains,
        utxo_count: v.utxo_count,
        cosigner_labels: v.cosigner_labels,
    }
}

fn to_proto_partial_inspection(i: PartialTxInspection) -> proto::PartialTxInspection {
    proto::PartialTxInspection {
        txid_hex: i.txid_hex,
        sighash_hex: i.sighash_hex,
        estimated_bytes: i.estimated_bytes,
        total_in_grains: i.total_in_grains,
        total_out_grains: i.total_out_grains,
        fee_grains: i.fee_grains,
        high_fee_warning: i.high_fee_warning,
        outputs: i
            .outputs
            .into_iter()
            .map(|o: PartialTxOutputInspection| proto::PartialTxOutputInspection {
                addr_version: o.addr_version,
                addr_hash_hex: o.addr_hash_hex,
                address_bech32m: o.address_bech32m,
                amount_grains: o.amount_grains,
                is_vault_change: o.is_vault_change,
            })
            .collect(),
        sig_progress: i
            .sig_progress
            .into_iter()
            .map(|p: PartialTxSigProgress| proto::PartialTxSigProgress {
                address_bech32m: p.address_bech32m,
                addr_hash_hex: p.addr_hash_hex,
                valid_sigs: p.valid_sigs,
                required_sigs: p.required_sigs,
            })
            .collect(),
        is_ready_to_finalize: i.is_ready_to_finalize,
    }
}

fn parse_hash32_hex(s: &str, label: &str) -> Result<Hash32, proto::ScrupleError> {
    let bytes = hex::decode(s.trim())
        .map_err(|e| proto::ScrupleError::InvalidArgument(format!("Invalid {label} hex: {e}")))?;
    bytes
        .try_into()
        .map_err(|_| proto::ScrupleError::InvalidArgument(format!("{label} must be 32 bytes (64 hex chars)")))
}

fn parse_pk83_hex(s: &str) -> Result<[u8; PK_LEN], proto::ScrupleError> {
    let bytes = hex::decode(s.trim())
        .map_err(|e| proto::ScrupleError::InvalidArgument(format!("Invalid SQIsign pubkey hex: {e}")))?;
    bytes
        .try_into()
        .map_err(|_| proto::ScrupleError::InvalidArgument("SQIsign pubkey must be 83 bytes".into()))
}

// ============================================================================
// Mode-2 Observer Subtree Verifier Cache (owned by ScrupleEngineHost)
// ============================================================================

#[derive(Default)]
struct ObserverCache {
    fed_cache: HashMap<String, FederationInfo>,
    fed_order: VecDeque<String>,
    subtree_cache: HashMap<(String, u32, u32), (MerkleRootResponse, MerkleSubtreeResponse)>,
    subtree_order: VecDeque<(String, u32, u32)>,
}

impl ObserverCache {
    fn clear(&mut self) {
        self.fed_cache.clear();
        self.fed_order.clear();
        self.subtree_cache.clear();
        self.subtree_order.clear();
    }
}

fn resolve_canonical_guardian_urls(info: &FederationInfo, allow_onion: bool) -> Vec<String> {
    let policy = GatewayUrlPolicy::strict_mainnet(allow_onion);
    let mut urls = Vec::new();
    for g in &info.custody.guardians {
        if let Ok(canon) = validate_untrusted_gateway_url(&g.url, policy)
            && !urls.contains(&canon)
        {
            urls.push(canon);
        }
    }
    urls
}

fn build_observer_url(
    fed_hex: &str,
    canonical_base: &str,
    path: &str,
    default_cors_proxy: Option<&str>,
    cors_proxies: &BTreeMap<String, String>,
) -> String {
    let target = format!("{}{}", canonical_base.trim_end_matches('/'), path);
    #[cfg(target_arch = "wasm32")]
    {
        let proxy = cors_proxies
            .get(&fed_hex.trim().to_ascii_lowercase())
            .map(String::as_str)
            .or(default_cors_proxy);
        if let Some(p) = proxy {
            let clean = p.trim().trim_end_matches('/');
            if !clean.is_empty() {
                return format!("{clean}/{target}");
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (fed_hex, default_cors_proxy, cors_proxies);
    target
}

// ============================================================================
// Unified ScrupleEngineHost
// ============================================================================

struct ActiveEngines<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    owner_pubkey: String,
    ecash: ScrupleEcashEngine<T, S, P, C>,
    onchain: ScrupleOnChainEngine<T, S, C>,
}

/// Unified host owning active Scruple eCash + L1 engines and Mode-2 observer cache.
pub struct ScrupleEngineHost<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    transport: Arc<T>,
    storage: Arc<S>,
    prover: Arc<P>,
    clock: Arc<C>,
    active: Option<ActiveEngines<T, S, P, C>>,
    observer: ObserverCache,
}

impl<T, S, P, C> ScrupleEngineHost<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    pub fn new(transport: Arc<T>, storage: Arc<S>, prover: Arc<P>, clock: Arc<C>) -> Self {
        Self {
            transport,
            storage,
            prover,
            clock,
            active: None,
            observer: ObserverCache::default(),
        }
    }

    pub fn clear_active(&mut self) {
        self.active = None;
        self.observer.clear();
    }

    pub fn active_owner_pubkey(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.owner_pubkey.as_str())
    }

    fn require_active(&self) -> Result<&ActiveEngines<T, S, P, C>, proto::ScrupleError> {
        self.active
            .as_ref()
            .ok_or_else(|| proto::ScrupleError::InvalidArgument("Scruple wallet is not initialized".into()))
    }

    fn require_active_mut(&mut self) -> Result<&mut ActiveEngines<T, S, P, C>, proto::ScrupleError> {
        self.active
            .as_mut()
            .ok_or_else(|| proto::ScrupleError::InvalidArgument("Scruple wallet is not initialized".into()))
    }

    async fn ensure_fresh(&mut self) -> Result<(), proto::ScrupleError> {
        let Some(ref mut pair) = self.active else {
            return Ok(());
        };
        if self.storage.has_external_revision_bump(&pair.owner_pubkey).await {
            pair.ecash
                .reload_from_storage()
                .await
                .map_err(|e| proto::ScrupleError::Storage(format!("Failed to reload eCash vault after sibling-tab update: {e}")))?;
            pair.onchain
                .reload_from_storage()
                .await
                .map_err(|e| proto::ScrupleError::Storage(format!("Failed to reload L1 vault after sibling-tab update: {e}")))?;
        }
        Ok(())
    }

    fn project_active(&mut self) -> Option<Box<proto::ScrupleProjectedSnapshot>> {
        let pair = self.active.as_mut()?;
        Some(Box::new(project_snapshot(
            &pair.owner_pubkey,
            &pair.ecash,
            &mut pair.onchain,
        )))
    }

    fn resolve_target_fed(
        ecash: &ScrupleEcashEngine<T, S, P, C>,
        explicit: Option<&str>,
        default_pref: Option<&str>,
    ) -> Result<Hash32, proto::ScrupleError> {
        if let Some(hex_id) = explicit.filter(|s| !s.trim().is_empty()) {
            return parse_hash32_hex(hex_id, "federation ID");
        }
        let balances = ecash.balances();
        if let Some(pref_hex) = default_pref
            && balances.iter().any(|b| b.federation_id == pref_hex)
        {
            return parse_hash32_hex(pref_hex, "federation ID");
        }
        if let Some(best) = balances.iter().max_by_key(|b| b.unspent_grains) {
            return parse_hash32_hex(&best.federation_id, "federation ID");
        }
        Err(proto::ScrupleError::InvalidArgument(
            "No Scruple federation joined yet. Join a federation in the eCash tab first.".into(),
        ))
    }

    /// Execute one [`proto::ScrupleWorkerRequest`] and return a structured [`proto::ScrupleWorkerOutcome`]
    /// preserving typed errors (including `OutcomeAmbiguous`, `CorsBlocked`, and `Api { 401, 1007 }`)
    /// plus any updated snapshot when partial state changed prior to an error.
    pub async fn dispatch(
        &mut self,
        req: proto::ScrupleWorkerRequest,
        mut on_label: impl FnMut(&str),
    ) -> proto::ScrupleWorkerOutcome {
        match self.dispatch_inner(req, &mut on_label).await {
            Ok(response) => proto::ScrupleWorkerOutcome::Ok { response },
            Err((error, include_snapshot)) => proto::ScrupleWorkerOutcome::Err {
                error,
                snapshot: if include_snapshot {
                    self.project_active()
                } else {
                    None
                },
            },
        }
    }

    async fn dispatch_inner(
        &mut self,
        req: proto::ScrupleWorkerRequest,
        on_label: &mut dyn FnMut(&str),
    ) -> Result<proto::ScrupleWorkerResponse, (proto::ScrupleError, bool)> {
        use proto::ScrupleWorkerRequest as Req;
        use proto::ScrupleWorkerResponse as Resp;

        match req {
            Req::Warmup => Ok(Resp::Ok),
            Req::Shutdown => {
                self.clear_active();
                Ok(Resp::Ok)
            }
            Req::ClearObserverCache => {
                self.observer.clear();
                Ok(Resp::Ok)
            }
            Req::EnsureFreshAndSnapshot { owner_pubkey } => {
                let norm = owner_pubkey.trim().to_ascii_lowercase();
                if self
                    .active
                    .as_ref()
                    .is_some_and(|p| p.owner_pubkey == norm)
                {
                    self.ensure_fresh().await.map_err(|e| (e, false))?;
                    let snap = self.project_active().expect("active checked above");
                    Ok(Resp::SnapshotOpt {
                        snapshot: Some(snap),
                    })
                } else {
                    Ok(Resp::SnapshotOpt { snapshot: None })
                }
            }
            Req::Init {
                owner_pubkey,
                mnemonic,
                electrum_url,
                default_cors_proxy_url,
                cors_proxies,
                soft_balance_cap_grains,
                default_mint_dismissed,
                allow_onion_http,
                ecash_counter_hwm,
                mint_claim_counter_hwm,
                l1_next_receive_hwm,
                l1_next_change_hwm,
                legacy_unsent_tips,
                skip_mint_quote_ids,
                subseed_index,
                subseed_token,
            } => {
                let owner_pubkey = owner_pubkey.trim().to_ascii_lowercase();
                self.storage.reconcile_orphaned_restore_staging(&owner_pubkey).await;

                let onchain_key = format!("scruple_onchain_{owner_pubkey}");
                let trimmed_subseed_token = subseed_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let mut ecash = if let Some(tok) = trimmed_subseed_token {
                    let (idx, _) = decode_sip0003_sub_seed_token(tok)
                        .map_err(|e| (to_proto_error(e), false))?;
                    let ecash_key = format!("scruple_ecash_{owner_pubkey}_sub{idx}");
                    ScrupleEcashEngine::open_from_sub_seed_token(
                        tok,
                        Network::Mainnet,
                        ecash_key,
                        Arc::clone(&self.transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.prover),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), false))?
                } else if let Some(idx) = subseed_index {
                    let ecash_key = format!("scruple_ecash_{owner_pubkey}_sub{idx}");
                    ScrupleEcashEngine::open_from_mnemonic_with_subseed(
                        &mnemonic,
                        Some(idx),
                        Network::Mainnet,
                        ecash_key,
                        Arc::clone(&self.transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.prover),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), false))?
                } else {
                    let ecash_key = format!("scruple_ecash_{owner_pubkey}");
                    ScrupleEcashEngine::open_from_mnemonic(
                        &mnemonic,
                        Network::Mainnet,
                        ecash_key,
                        Arc::clone(&self.transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.prover),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), false))?
                };

                let mut onchain = ScrupleOnChainEngine::open_from_mnemonic(
                    &mnemonic,
                    Network::Mainnet,
                    onchain_key,
                    Some(&electrum_url),
                    Arc::clone(&self.transport),
                    Arc::clone(&self.storage),
                    Arc::clone(&self.clock),
                )
                .await
                .map_err(|e| (to_proto_error(e), false))?;

                let fresh_ecash_device = !ecash.had_existing_vault();
                let mut migrated_legacy = false;
                if !legacy_unsent_tips.is_empty() {
                    let converted: Vec<StoredUnsentTipRecord> = legacy_unsent_tips
                        .into_iter()
                        .map(from_proto_unsent_tip)
                        .collect();
                    if ecash.migrate_legacy_unsent_tips(converted).await.is_ok() {
                        migrated_legacy = true;
                    }
                }

                // Only apply shared NIP-78 root-seed eCash counter HWMs on primary root-seed
                // vaults; isolated SIP-0003 sub-seed wallets own an independent counter space.
                if !ecash.is_sub_seed() {
                    let _ = ecash
                        .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                        .await;
                }
                let _ = onchain
                    .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                    .await;

                ecash.set_allow_onion_http(allow_onion_http);
                if let Some(ref gp) = default_cors_proxy_url {
                    let _ = ecash.set_default_cors_proxy(Some(gp.clone()));
                }
                for (fed_hex, proxy_url) in &cors_proxies {
                    if let Ok(fed_id) = parse_hash32_hex(fed_hex, "federation ID") {
                        let _ = ecash
                            .set_federation_cors_proxy(&fed_id, Some(proxy_url.clone()))
                            .await;
                    }
                }
                if let Some(cap) = soft_balance_cap_grains {
                    let fids: Vec<Hash32> = ecash
                        .state()
                        .federations
                        .values()
                        .map(|f| f.info.federation_id)
                        .collect();
                    for fid in fids {
                        let _ = ecash.set_soft_balance_cap(&fid, cap).await;
                    }
                }

                let mut startup_warning: Option<proto::ScrupleError> = None;

                if ecash.state().federations.is_empty() && !default_mint_dismissed {
                    let default_proxy = cors_proxies
                        .get("default")
                        .cloned()
                        .or_else(|| default_cors_proxy_url.clone());
                    if let Err(e) = ecash
                        .join_federation(&[DEFAULT_FEDERATION_URL.to_string()], default_proxy)
                        .await
                    {
                        startup_warning = Some(to_proto_error(e));
                    }
                }

                if fresh_ecash_device && !ecash.state().federations.is_empty() {
                    on_label("Probing seed counters on fresh device…");
                    let fids: Vec<Hash32> = ecash
                        .state()
                        .federations
                        .values()
                        .map(|f| f.info.federation_id)
                        .collect();
                    let mut restored_any = false;
                    for fid in fids {
                        if let Ok(summary) = ecash
                            .restore_federation(&fid, DEFAULT_RESTORE_GAP_LIMIT)
                            .await
                            && summary.total_hints_found > 0
                        {
                            restored_any = true;
                        }
                    }
                    if !ecash.is_sub_seed() {
                        let _ = ecash
                            .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                            .await;
                        if restored_any {
                            let _ = ecash.mark_subseed_index_needs_confirmation().await;
                        }
                    }
                }

                if let Err(e) = onchain.sync().await {
                    startup_warning = Some(to_proto_error(e));
                }
                let _ = onchain
                    .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                    .await;

                let opts = RecoveryOptions {
                    skip_mint_quote_ids: skip_mint_quote_ids.into_iter().collect(),
                    active_watch_quote_ids: None,
                };
                let recovery = match ecash.recover_pending_with_options(&opts).await {
                    Ok(s) => to_proto_recovery(s),
                    Err(e) => proto::RecoverySummary {
                        errors: vec![e.to_string()],
                        ..Default::default()
                    },
                };

                let snapshot = Box::new(project_snapshot(&owner_pubkey, &ecash, &mut onchain));
                self.active = Some(ActiveEngines {
                    owner_pubkey,
                    ecash,
                    onchain,
                });

                Ok(Resp::InitResult {
                    snapshot,
                    migrated_legacy_unsent_tips: migrated_legacy,
                    recovery,
                    startup_warning,
                })
            }
            Req::ApplyPrefs {
                allow_onion_http,
                default_cors_proxy_url,
                ecash_counter_hwm,
                mint_claim_counter_hwm,
                l1_next_receive_hwm,
                l1_next_change_hwm,
            } => {
                if let Some(ref mut pair) = self.active {
                    pair.ecash.set_allow_onion_http(allow_onion_http);
                    let _ = pair.ecash.set_default_cors_proxy(default_cors_proxy_url);
                    if !pair.ecash.is_sub_seed() {
                        let _ = pair
                            .ecash
                            .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                            .await;
                    }
                    let _ = pair
                        .onchain
                        .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                        .await;
                }
                Ok(Resp::SnapshotOpt {
                    snapshot: self.project_active(),
                })
            }
            Req::SyncAll {
                skip_mint_quote_ids,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let mut last_warning: Option<proto::ScrupleError> = None;
                if let Err(e) = pair.onchain.sync().await {
                    last_warning = Some(to_proto_error(e));
                }
                let fed_ids: Vec<Hash32> = pair
                    .ecash
                    .state()
                    .federations
                    .values()
                    .map(|f| f.info.federation_id)
                    .collect();
                for fed_id in fed_ids {
                    if let Err(e) = pair.ecash.sync_federation_and_notes(&fed_id).await {
                        last_warning = Some(to_proto_error(e));
                    }
                }
                let opts = RecoveryOptions {
                    skip_mint_quote_ids: skip_mint_quote_ids.into_iter().collect(),
                    active_watch_quote_ids: None,
                };
                let summary = match pair.ecash.recover_pending_with_options(&opts).await {
                    Ok(s) => to_proto_recovery(s),
                    Err(e) => proto::RecoverySummary {
                        errors: vec![e.to_string()],
                        ..Default::default()
                    },
                };
                let snapshot = self.project_active().expect("active");
                Ok(Resp::RecoveryWithSnapshot {
                    summary,
                    snapshot,
                    last_warning,
                })
            }
            Req::RecoverPending {
                skip_mint_quote_ids,
                active_watch_quote_ids,
            } => {
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let opts = RecoveryOptions {
                    skip_mint_quote_ids: skip_mint_quote_ids.into_iter().collect(),
                    active_watch_quote_ids: active_watch_quote_ids
                        .map(|v| v.into_iter().collect()),
                };
                let summary = match pair.ecash.recover_pending_with_options(&opts).await {
                    Ok(s) => to_proto_recovery(s),
                    Err(e) => proto::RecoverySummary {
                        errors: vec![e.to_string()],
                        ..Default::default()
                    },
                };
                let snapshot = self.project_active().expect("active");
                Ok(Resp::RecoveryWithSnapshot {
                    summary,
                    snapshot,
                    last_warning: None,
                })
            }
            Req::SyncOnchain => {
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.onchain
                    .sync()
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::SyncIncremental {
                changed_addr_hashes,
                include_pending_mints,
                skip_mint_quote_ids,
                active_watch_quote_ids,
            } => {
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let _ = pair
                    .onchain
                    .sync_incremental(changed_addr_hashes.as_deref())
                    .await;
                let summary = if include_pending_mints
                    && !pair.ecash.state().pending_mint_quotes.is_empty()
                {
                    let opts = RecoveryOptions {
                        skip_mint_quote_ids: skip_mint_quote_ids.into_iter().collect(),
                        active_watch_quote_ids: active_watch_quote_ids
                            .map(|v| v.into_iter().collect()),
                    };
                    match pair.ecash.recover_pending_with_options(&opts).await {
                        Ok(s) => to_proto_recovery(s),
                        Err(e) => proto::RecoverySummary {
                            errors: vec![e.to_string()],
                            ..Default::default()
                        },
                    }
                } else {
                    proto::RecoverySummary::default()
                };
                let snapshot = self.project_active().expect("active");
                Ok(Resp::RecoveryWithSnapshot {
                    summary,
                    snapshot,
                    last_warning: None,
                })
            }
            Req::PrioritizedWsAddrHashes { limit } => {
                let values = self
                    .active
                    .as_ref()
                    .map(|p| p.onchain.prioritized_ws_addr_hashes(limit))
                    .unwrap_or_default();
                Ok(Resp::StringList { values })
            }
            Req::JoinFederation {
                canonical_url,
                additional_urls,
                effective_cors_proxy,
                expected_fed_id_hex,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let expected_fed_id = match expected_fed_id_hex
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(hex_str) => Some(
                        parse_hash32_hex(hex_str, "expected federation ID")
                            .map_err(|e| (e, false))?,
                    ),
                    None => None,
                };
                let mut bootstrap_urls = Vec::with_capacity(1 + additional_urls.len());
                if !canonical_url.trim().is_empty() {
                    bootstrap_urls.push(canonical_url);
                }
                bootstrap_urls.extend(additional_urls);
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let rec = pair
                    .ecash
                    .join_federation_pinned(
                        &bootstrap_urls,
                        effective_cors_proxy,
                        expected_fed_id.as_ref(),
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let fed_hex = hex::encode(rec.federation_id);
                let snapshot = self.project_active().expect("active");
                Ok(Resp::StringWithSnapshot {
                    value: fed_hex,
                    snapshot,
                })
            }
            Req::RemoveFederation { fed_id_hex } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let leaving_default = pair
                    .ecash
                    .state()
                    .federations
                    .get(&hex::encode(fed_id))
                    .is_some_and(|f| {
                        f.guardian_urls
                            .iter()
                            .any(|u| u.eq_ignore_ascii_case(DEFAULT_FEDERATION_URL))
                    });
                pair.ecash
                    .remove_federation(&fed_id)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BoolWithSnapshot {
                    value: leaving_default,
                    snapshot,
                })
            }
            Req::SetSoftBalanceCap {
                fed_id_hex,
                cap_grains,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.ecash
                    .set_soft_balance_cap(&fed_id, cap_grains)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::GetFederationReserves { fed_id_hex } => {
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active().map_err(|e| (e, false))?;
                let value = pair
                    .ecash
                    .get_federation_reserves(&fed_id)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::JsonValue { value })
            }
            Req::SetDefaultCorsProxy { cors_proxy_url } => {
                if let Some(ref mut pair) = self.active {
                    pair.ecash
                        .set_default_cors_proxy(cors_proxy_url)
                        .map_err(|e| (to_proto_error(e), false))?;
                }
                Ok(Resp::SnapshotOpt {
                    snapshot: self.project_active(),
                })
            }
            Req::SetFederationCorsProxy {
                fed_id_hex,
                cors_proxy_url,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.ecash
                    .set_federation_cors_proxy(&fed_id, cors_proxy_url)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::SetElectrumUrl { url } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.onchain
                    .set_electrum_url(&url)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let _ = pair.onchain.sync().await;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::SetUtxoLabel { op_key, label } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.onchain
                    .set_utxo_label(&op_key, &label)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::SetUtxoFrozen { op_key, frozen } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.onchain
                    .set_utxo_frozen(&op_key, frozen)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::SetAddressLabel { address, label } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.onchain
                    .set_address_label(&address, &label)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::ClearStaleL1Pending { txid } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let removed = pair
                    .onchain
                    .clear_stale_pending(&txid)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BoolWithSnapshot {
                    value: removed,
                    snapshot,
                })
            }
            Req::ClearAllStaleL1Pending => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let count = pair
                    .onchain
                    .clear_all_stale_pending()
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::UsizeWithSnapshot {
                    value: count,
                    snapshot,
                })
            }
            Req::AllocateReceiveAddress => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let addr = pair
                    .onchain
                    .allocate_receive_address()
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::AllocateAddressResult {
                    address: addr.address,
                    addr_hash_hex: addr.addr_hash_hex,
                    snapshot,
                })
            }
            Req::EstimateL1Fee {
                amount_grains,
                fee_rate_override,
                selected_outpoints,
            } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let estimate = pair
                    .onchain
                    .estimate_send_fee_with_control(
                        amount_grains,
                        fee_rate_override,
                        selected_outpoints.as_deref(),
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::L1FeeEstimate {
                    estimate: to_proto_l1_fee(estimate),
                })
            }
            Req::SendL1 {
                recipient_address,
                amount_grains,
                fee_rate_override,
                fast_fluff,
                selected_outpoints,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let res = match selected_outpoints.as_deref().filter(|s| !s.is_empty()) {
                    Some(sel) => {
                        pair.onchain
                            .send_with_coin_control(
                                &recipient_address,
                                amount_grains,
                                fee_rate_override,
                                fast_fluff,
                                Some(sel),
                            )
                            .await
                    }
                    None => {
                        pair.onchain
                            .send_with_options(
                                &recipient_address,
                                amount_grains,
                                fee_rate_override,
                                fast_fluff,
                            )
                            .await
                    }
                }
                .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::OnChainSendWithSnapshot {
                    result: to_proto_onchain_send(res),
                    snapshot,
                })
            }
            Req::SendL1Batch {
                recipients,
                fee_rate_override,
                fast_fluff,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let res = pair
                    .onchain
                    .send_batch(&recipients, fee_rate_override, fast_fluff)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::OnChainSendWithSnapshot {
                    result: to_proto_onchain_send(res),
                    snapshot,
                })
            }
            Req::SendL1MaxFitting {
                recipient_address,
                fee_rate_override,
                selected_outpoints,
                fast_fluff,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let sel = selected_outpoints.as_deref().filter(|s| !s.is_empty());
                let (res, skipped) = pair
                    .onchain
                    .send_max_fitting(&recipient_address, fee_rate_override, sel, fast_fluff)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::OnChainMaxFittingWithSnapshot {
                    result: to_proto_onchain_send(res),
                    skipped_utxo_count: skipped,
                    snapshot,
                })
            }
            Req::BumpL1TxFee {
                old_txid,
                additional_fee_grains,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let res = pair
                    .onchain
                    .bump_tx_fee(&old_txid, additional_fee_grains)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::OnChainSendWithSnapshot {
                    result: to_proto_onchain_send(res),
                    snapshot,
                })
            }
            Req::SendEcashBearer {
                fed_id_hex,
                default_federation_id,
                amount_grains,
                memo,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let res = pair
                    .ecash
                    .send_bearer(&fed_id, amount_grains, &memo)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::SendResultWithSnapshot {
                    result: to_proto_send_result(res),
                    snapshot,
                })
            }
            Req::SendEcashP2pk {
                fed_id_hex,
                default_federation_id,
                amount_grains,
                receiver_pk_hex,
                locktime,
                secret_override_hex,
                memo,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let receiver_pk = parse_pk83_hex(&receiver_pk_hex).map_err(|e| (e, false))?;
                let secret_override = match secret_override_hex {
                    Some(ref h) => Some(parse_hash32_hex(h, "secret_override").map_err(|e| (e, false))?),
                    None => None,
                };
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let res = pair
                    .ecash
                    .send_p2pk(
                        &fed_id,
                        amount_grains,
                        receiver_pk,
                        locktime,
                        secret_override,
                        &memo,
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::SendResultWithSnapshot {
                    result: to_proto_send_result(res),
                    snapshot,
                })
            }
            Req::ReceiveEcashToken {
                raw_token,
                bypass_soft_cap,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (outcome, _) = pair
                    .ecash
                    .receive_token_with_outcome(&raw_token, bypass_soft_cap)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let fed_hex = hex::encode(outcome.note.fed_id);
                let swap_fee = pair
                    .ecash
                    .state()
                    .federations
                    .get(&fed_hex)
                    .map(|f| f.info.fees.swap_fee_grains)
                    .unwrap_or(0);
                let snapshot = self.project_active().expect("active");
                Ok(Resp::ReceiveOutcomeWithSnapshot {
                    outcome: to_proto_receive_outcome(outcome, swap_fee),
                    snapshot,
                })
            }
            Req::ReceiveEcashTokenWithTipContext { raw_token, tip_ctx } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (note, _) = pair
                    .ecash
                    .receive_token_with_tip_context(&raw_token, Some(from_proto_tip_ctx(tip_ctx)))
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::NoteWithSnapshot {
                    note: to_proto_note(note),
                    snapshot,
                })
            }
            Req::ReceiveEcashTokensBatchWithTipContexts {
                raw_tokens,
                tip_ctxs,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let ctxs: Vec<TipActivityContext> =
                    tip_ctxs.into_iter().map(from_proto_tip_ctx).collect();
                pair.ecash
                    .receive_tokens_batch_with_tip_contexts(&raw_tokens, Some(&ctxs))
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::ClaimHtlcToken {
                raw_token,
                preimage_hex,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let preimage: Hash32 = if let Some(ref phex) = preimage_hex
                    && !phex.trim().is_empty()
                {
                    parse_hash32_hex(phex, "HTLC preimage").map_err(|e| (e, false))?
                } else {
                    let decoded = decode_token_offline(&raw_token)
                        .map_err(|e| (to_proto_error(e), false))?;
                    let digest_hex = decoded
                        .notes
                        .first()
                        .and_then(|n| match &n.lock {
                            DecodedLock::Htlc { htlc_digest_hex, .. } => {
                                Some(htlc_digest_hex.clone())
                            }
                            _ => None,
                        })
                        .ok_or_else(|| {
                            (
                                proto::ScrupleError::InvalidArgument(
                                    "Token does not contain an HTLC lock".into(),
                                ),
                                false,
                            )
                        })?;
                    *pair.ecash.find_htlc_preimage(&digest_hex).ok_or_else(|| {
                        (
                            proto::ScrupleError::InvalidArgument(
                                "Preimage not stored locally — paste the 64-hex HTLC preimage to claim".into(),
                            ),
                            false,
                        )
                    })?
                };
                let (note, _) = pair
                    .ecash
                    .htlc_claim(&raw_token, preimage)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::NoteWithSnapshot {
                    note: to_proto_note(note),
                    snapshot,
                })
            }
            Req::RefundHtlcToken { raw_token } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (note, _) = pair
                    .ecash
                    .htlc_refund(&raw_token)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::NoteWithSnapshot {
                    note: to_proto_note(note),
                    snapshot,
                })
            }
            Req::RequestMintQuote {
                fed_id_hex,
                default_federation_id,
                amount_grains,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let quote = pair
                    .ecash
                    .request_mint_quote(&fed_id, amount_grains)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::MintQuoteWithSnapshot {
                    quote: to_proto_mint_quote(quote),
                    snapshot,
                })
            }
            Req::BridgeDepositL1ToEcash {
                fed_id_hex,
                default_federation_id,
                amount_grains,
                fee_rate_override,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let ActiveEngines { ecash, onchain, .. } = pair;
                let res =
                    deposit_l1_to_ecash(onchain, ecash, &fed_id, amount_grains, fee_rate_override)
                        .await
                        .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BridgeDepositWithSnapshot {
                    result: proto::BridgeDepositResult {
                        fed_id_hex: res.fed_id_hex,
                        quote_id: res.quote_id,
                        vault_address: res.vault_address,
                        l1_send: to_proto_onchain_send(res.l1_send),
                    },
                    snapshot,
                })
            }
            Req::PayMintQuoteFromL1 {
                quote_id,
                fee_rate_override,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let pq = pair
                    .ecash
                    .state()
                    .pending_mint_quotes
                    .get(&quote_id)
                    .cloned()
                    .ok_or_else(|| {
                        (
                            proto::ScrupleError::InvalidArgument(format!(
                                "Unknown deposit quote {quote_id}"
                            )),
                            false,
                        )
                    })?;
                let res = pair
                    .onchain
                    .send_with_options(
                        &pq.quote.address,
                        pq.quote.amount_grains,
                        fee_rate_override,
                        false,
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::PayMintQuoteResult {
                    result: to_proto_onchain_send(res),
                    vault_address: pq.quote.address,
                    snapshot,
                })
            }
            Req::GetOutgoingTokenSecret { outgoing_id } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let tok = pair
                    .ecash
                    .state()
                    .outgoing_tokens
                    .iter()
                    .find(|t| t.id == outgoing_id)
                    .map(|t| t.token.clone())
                    .ok_or_else(|| {
                        (
                            proto::ScrupleError::InvalidArgument("Outgoing token not found".into()),
                            false,
                        )
                    })?;
                Ok(Resp::StringValue { value: tok })
            }
            Req::ConsolidateEcashNotes {
                fed_id_hex,
                default_federation_id,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let swaps = pair
                    .ecash
                    .consolidate_notes(&fed_id)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::UsizeWithSnapshot {
                    value: swaps,
                    snapshot,
                })
            }
            Req::ReclaimOutgoingToken { outgoing_id } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (note, _) = pair
                    .ecash
                    .reclaim_outgoing(&outgoing_id)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::NoteWithSnapshot {
                    note: to_proto_note(note),
                    snapshot,
                })
            }
            Req::ReclaimExpiredP2pkToken { raw_token } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (note, _) = pair
                    .ecash
                    .reclaim_expired_p2pk(&raw_token)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::NoteWithSnapshot {
                    note: to_proto_note(note),
                    snapshot,
                })
            }
            Req::RotateTipLockKey => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (new_pk, prev_pks) = pair
                    .ecash
                    .rotate_tip_lock_key()
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::RotateTipKeyResult {
                    new_pk,
                    prev_pks,
                    snapshot,
                })
            }
            Req::PollMintQuoteNow {
                fed_id_hex,
                quote_id,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let quote = pair
                    .ecash
                    .poll_mint_quote(&fed_id, &quote_id)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::MintQuoteWithSnapshot {
                    quote: to_proto_mint_quote(quote),
                    snapshot,
                })
            }
            Req::ClaimMintQuoteNow {
                fed_id_hex,
                quote_id,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (note, _) = pair
                    .ecash
                    .claim_mint_quote(&fed_id, &quote_id)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::NoteWithSnapshot {
                    note: to_proto_note(note),
                    snapshot,
                })
            }
            Req::DismissPendingMintQuote { quote_id } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let _ = pair.ecash.dismiss_pending_mint_quote(&quote_id).await;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::BridgeWithdrawEcashToL1 {
                fed_id_hex,
                default_federation_id,
                amount_grains,
                speed,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let ActiveEngines { ecash, onchain, .. } = pair;
                let res = withdraw_ecash_to_l1(
                    onchain,
                    ecash,
                    &fed_id,
                    amount_grains,
                    from_proto_melt_speed(speed),
                )
                .await
                .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BridgeWithdrawWithSnapshot {
                    result: proto::BridgeWithdrawResult {
                        fed_id_hex: res.fed_id_hex,
                        receive_address: res.receive_address,
                        receive_hd_index: res.receive_hd_index,
                        quote_id: res.melt.quote.quote_id,
                        melt_amount_grains: res.melt.melt_amount_grains,
                        fee_reserve_grains: res.melt.fee_reserve_grains,
                        change_grains: res.melt.change_grains,
                        state: to_proto_melt_state(res.melt.response.state),
                    },
                    snapshot,
                })
            }
            Req::RestoreEcashFederation {
                fed_id_hex,
                default_federation_id,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let summary = pair
                    .ecash
                    .restore_federation(&fed_id, DEFAULT_RESTORE_GAP_LIMIT)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::RestoreWithSnapshot {
                    summary: to_proto_restore(summary),
                    snapshot,
                })
            }
            Req::MigrateRetiredEcashNotes { fed_id_hex } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = parse_hash32_hex(&fed_id_hex, "federation ID").map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let count = pair
                    .ecash
                    .migrate_retired_notes(&fed_id)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::UsizeWithSnapshot {
                    value: count,
                    snapshot,
                })
            }
            Req::FullWalletRestore {
                owner_pubkey,
                mnemonic,
                validated_urls,
                electrum_url,
                default_cors_proxy_url,
                cors_proxies,
                soft_balance_cap_grains,
                allow_onion_http,
                ecash_counter_hwm,
                mint_claim_counter_hwm,
                l1_next_receive_hwm,
                l1_next_change_hwm,
                subseed_index,
            } => {
                let owner_pk = owner_pubkey.trim().to_ascii_lowercase();
                let (existing_urls, existing_unsent_tips, existing_cors_proxies, existing_connector) =
                    if let Some(pair) = self.active.as_ref().filter(|p| p.owner_pubkey == owner_pk) {
                        let urls: Vec<String> = pair
                            .ecash
                            .state()
                            .federations
                            .values()
                            .filter_map(|f| f.guardian_urls.first().cloned())
                            .collect();
                        let unsent = pair.ecash.stored_unsent_tips().to_vec();
                        let proxies: BTreeMap<String, String> = pair
                            .ecash
                            .state()
                            .federations
                            .iter()
                            .filter_map(|(fid, f)| {
                                f.cors_proxy_url.clone().map(|p| (fid.clone(), p))
                            })
                            .collect();
                        let conn = pair.ecash.scruplepay_merchant_connector().cloned();
                        (urls, unsent, proxies, conn)
                    } else {
                        (Vec::new(), Vec::new(), BTreeMap::new(), None)
                    };

                let mut merged_urls = validated_urls;
                let mut seen: BTreeSet<String> = merged_urls
                    .iter()
                    .map(|u| u.to_ascii_lowercase())
                    .collect();
                for url in existing_urls {
                    if let Ok(canon) = validate_untrusted_gateway_url(
                        &url,
                        GatewayUrlPolicy::strict_mainnet(allow_onion_http),
                    ) && seen.insert(canon.to_ascii_lowercase())
                    {
                        merged_urls.push(canon);
                    }
                }

                let ecash_live_key = match subseed_index {
                    Some(idx) => format!("scruple_ecash_{owner_pk}_sub{idx}"),
                    None => format!("scruple_ecash_{owner_pk}"),
                };
                let onchain_live_key = format!("scruple_onchain_{owner_pk}");
                let ecash_stage_key = format!("scruple_ecash_restore_stage_{owner_pk}");
                let onchain_stage_key = format!("scruple_onchain_restore_stage_{owner_pk}");

                self.storage
                    .cleanup_staged_restore_blobs(&owner_pk, &ecash_stage_key, &onchain_stage_key)
                    .await;

                let mut mints_scanned = 0usize;
                let mut mints_failed: Vec<(String, String)> = Vec::new();
                let mut ecash_notes_restored = 0usize;
                let mut ecash_grains_restored = 0u64;
                let mut warnings: Vec<String> = Vec::new();

                let mut staged_ecash = ScrupleEcashEngine::open_from_mnemonic_with_subseed(
                    &mnemonic,
                    subseed_index,
                    Network::Mainnet,
                    ecash_stage_key.clone(),
                    Arc::clone(&self.transport),
                    Arc::clone(&self.storage),
                    Arc::clone(&self.prover),
                    Arc::clone(&self.clock),
                )
                .await
                .map_err(|e| (proto::ScrupleError::Storage(format!("Failed to initialize staged eCash restore: {e}")), false))?;

                staged_ecash.set_allow_onion_http(allow_onion_http);
                if let Some(ref gp) = default_cors_proxy_url {
                    let _ = staged_ecash.set_default_cors_proxy(Some(gp.clone()));
                }
                if !existing_unsent_tips.is_empty() {
                    let _ = staged_ecash
                        .migrate_legacy_unsent_tips(existing_unsent_tips)
                        .await;
                }
                if existing_connector.is_some() {
                    let _ = staged_ecash
                        .set_scruplepay_merchant_connector(existing_connector)
                        .await;
                }

                let mut staged_onchain = ScrupleOnChainEngine::open_from_mnemonic(
                    &mnemonic,
                    Network::Mainnet,
                    onchain_stage_key.clone(),
                    Some(&electrum_url),
                    Arc::clone(&self.transport),
                    Arc::clone(&self.storage),
                    Arc::clone(&self.clock),
                )
                .await
                .map_err(|e| (proto::ScrupleError::Storage(format!("Failed to initialize staged L1 restore: {e}")), false))?;

                let stage_res = async {
                    for url in &merged_urls {
                        if let Err(e) = staged_ecash
                            .join_federation(std::slice::from_ref(url), default_cors_proxy_url.clone())
                            .await
                        {
                            mints_failed.push((url.clone(), e.to_string()));
                        }
                    }
                    for (fid_hex, proxy_url) in existing_cors_proxies.into_iter().chain(cors_proxies) {
                        if let Ok(fid) = parse_hash32_hex(&fid_hex, "federation ID") {
                            let _ = staged_ecash
                                .set_federation_cors_proxy(&fid, Some(proxy_url))
                                .await;
                        }
                    }
                    if let Some(cap) = soft_balance_cap_grains {
                        let fids: Vec<Hash32> = staged_ecash
                            .state()
                            .federations
                            .values()
                            .map(|f| f.info.federation_id)
                            .collect();
                        for fid in fids {
                            let _ = staged_ecash.set_soft_balance_cap(&fid, cap).await;
                        }
                    }

                    on_label("Scanning eCash mints from seed…");
                    let fed_ids: Vec<(Hash32, String)> = staged_ecash
                        .state()
                        .federations
                        .values()
                        .map(|f| {
                            (
                                f.info.federation_id,
                                f.guardian_urls
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| hex::encode(f.info.federation_id)),
                            )
                        })
                        .collect();
                    for (fed_id, label) in fed_ids {
                        match staged_ecash
                            .restore_federation(&fed_id, DEFAULT_RESTORE_GAP_LIMIT)
                            .await
                        {
                            Ok(summary) => {
                                mints_scanned += 1;
                                ecash_notes_restored += summary.unspent_notes_restored;
                                ecash_grains_restored = ecash_grains_restored
                                    .saturating_add(summary.restored_balance_grains);
                            }
                            Err(e) => {
                                mints_failed.push((label, e.to_string()));
                            }
                        }
                    }
                    if !staged_ecash.is_sub_seed() {
                        let _ = staged_ecash
                            .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                            .await;
                        let _ = staged_ecash.mark_subseed_index_needs_confirmation().await;
                    }

                    on_label("Syncing Scruple L1 coins…");
                    if let Err(e) = staged_onchain.sync().await {
                        warnings.push(format!("L1 Electrum sync warning during restore: {e}"));
                    }
                    let _ = staged_onchain
                        .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                        .await;

                    let _ = staged_ecash.save().await;
                    let _ = staged_onchain.save().await;

                    let verify_ecash = ScrupleEcashEngine::open_from_mnemonic_with_subseed(
                        &mnemonic,
                        subseed_index,
                        Network::Mainnet,
                        ecash_stage_key.clone(),
                        Arc::clone(&self.transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.prover),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| proto::ScrupleError::Storage(format!("Staged eCash vault verification failed: {e}")))?;

                    let verify_onchain = ScrupleOnChainEngine::open_from_mnemonic(
                        &mnemonic,
                        Network::Mainnet,
                        onchain_stage_key.clone(),
                        Some(&electrum_url),
                        Arc::clone(&self.transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| proto::ScrupleError::Storage(format!("Staged L1 vault verification failed: {e}")))?;

                    let l1_bal = verify_onchain.balances();
                    let l1_utxos_found = verify_onchain.state().utxos.len();
                    let l1_spendable_grains = l1_bal.spendable_grains;
                    let owned_sqisign_pks = verify_ecash.all_user_lock_pubkeys_hex();
                    let joined_fed_ids: Vec<String> = verify_ecash
                        .state()
                        .federations
                        .keys()
                        .cloned()
                        .collect();
                    Ok::<_, proto::ScrupleError>((
                        l1_utxos_found,
                        l1_spendable_grains,
                        owned_sqisign_pks,
                        joined_fed_ids,
                    ))
                }
                .await;

                let (l1_utxos_found, l1_spendable_grains, owned_sqisign_pks, joined_fed_ids) =
                    match stage_res {
                        Ok(v) => v,
                        Err(e) => {
                            self.storage
                                .cleanup_staged_restore_blobs(
                                    &owner_pk,
                                    &ecash_stage_key,
                                    &onchain_stage_key,
                                )
                                .await;
                            return Err((e, false));
                        }
                    };

                self.storage
                    .promote_staged_vault_blobs(
                        &owner_pk,
                        &ecash_live_key,
                        &ecash_stage_key,
                        &onchain_live_key,
                        &onchain_stage_key,
                    )
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;

                if let Some(pair) = self.active.as_mut().filter(|p| p.owner_pubkey == owner_pk) {
                    pair.ecash
                        .reload_from_storage()
                        .await
                        .map_err(|e| (proto::ScrupleError::Storage(format!("Failed to reload committed eCash vault: {e}")), false))?;
                    pair.onchain
                        .reload_from_storage()
                        .await
                        .map_err(|e| (proto::ScrupleError::Storage(format!("Failed to reload committed L1 vault: {e}")), false))?;
                    pair.ecash.set_allow_onion_http(allow_onion_http);
                    if let Some(ref gp) = default_cors_proxy_url {
                        let _ = pair.ecash.set_default_cors_proxy(Some(gp.clone()));
                    }
                }

                Ok(Resp::FullRestoreResult {
                    mints_scanned,
                    mints_failed,
                    ecash_notes_restored,
                    ecash_grains_restored,
                    l1_utxos_found,
                    l1_spendable_grains,
                    warnings,
                    owned_sqisign_pks,
                    joined_fed_ids,
                    snapshot: self.project_active(),
                })
            }
            Req::MergeHistoricalTipActivity { records } => {
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let converted: Vec<EcashTxRecord> =
                    records.into_iter().map(from_proto_tx_record).collect();
                pair.ecash
                    .merge_historical_tip_activity(converted)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::RecordActivityDedup { record } => {
                if let Some(pair) = self.active.as_mut() {
                    let _ = pair
                        .ecash
                        .record_activity_dedup(from_proto_tx_record(record))
                        .await;
                }
                Ok(Resp::SnapshotOpt {
                    snapshot: self.project_active(),
                })
            }
            Req::UpsertStoredUnsentTip { record } => {
                if let Some(pair) = self.active.as_mut() {
                    let _ = pair
                        .ecash
                        .upsert_stored_unsent_tip(from_proto_unsent_tip(record))
                        .await;
                }
                Ok(Resp::SnapshotOpt {
                    snapshot: self.project_active(),
                })
            }
            Req::RemoveStoredUnsentTip { id } => {
                if let Some(pair) = self.active.as_mut() {
                    let _ = pair.ecash.remove_stored_unsent_tip(&id).await;
                }
                Ok(Resp::SnapshotOpt {
                    snapshot: self.project_active(),
                })
            }
            Req::GetStoredUnsentTip { id } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let rec = pair
                    .ecash
                    .stored_unsent_tips()
                    .iter()
                    .find(|t| t.id == id)
                    .cloned()
                    .ok_or_else(|| {
                        (
                            proto::ScrupleError::InvalidArgument("Stranded tip not found".into()),
                            false,
                        )
                    })?;
                Ok(Resp::StoredUnsentTip {
                    record: to_proto_unsent_tip(rec),
                })
            }
            Req::SetScruplePayMerchantConnector { record } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.ecash
                    .set_scruplepay_merchant_connector(record.map(from_proto_connector))
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::GetScruplePayMerchantConnector => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let record = pair
                    .ecash
                    .scruplepay_merchant_connector()
                    .cloned()
                    .map(to_proto_connector);
                Ok(Resp::ScruplePayMerchantConnector { record })
            }
            Req::VerifyL1PaymentDetailed {
                electrum_url,
                txid,
                expected_address,
                min_amount_grains,
                min_timestamp_secs,
                excluded_txids,
            } => {
                if min_amount_grains == 0 {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Expected Scruple L1 payment amount must be greater than 0 grains".into(),
                        ),
                        false,
                    ));
                }
                if let Some(pair) = self.active.as_ref() {
                    let res = pair
                        .onchain
                        .verify_payment_detailed_strict(
                            &txid,
                            &expected_address,
                            min_amount_grains,
                            true,
                            min_timestamp_secs,
                            &excluded_txids,
                        )
                        .await
                        .map_err(|e| (to_proto_error(e), false))?;
                    return Ok(Resp::L1PaymentVerification {
                        verification: res.map(to_proto_l1_verif),
                    });
                }

                let verif = verify_l1_stateless(
                    Arc::clone(&self.transport),
                    electrum_url,
                    &txid,
                    &expected_address,
                    min_amount_grains,
                    min_timestamp_secs,
                    &excluded_txids,
                )
                .await
                .map_err(|e| (e, false))?;
                Ok(Resp::L1PaymentVerification {
                    verification: verif,
                })
            }
            Req::ImportMultisigVaultBackup { json } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let vault = pair
                    .onchain
                    .import_multisig_vault_backup(&json)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let _ = pair.onchain.sync_multisig_vault(&vault.id).await;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::StringWithSnapshot {
                    value: vault.id,
                    snapshot,
                })
            }
            Req::ExportMultisigVaultBackup { vault_id } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let json = pair
                    .onchain
                    .export_multisig_vault_backup(&vault_id)
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::StringValue { value: json })
            }
            Req::RemoveMultisigVault { vault_id } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let removed = pair
                    .onchain
                    .remove_multisig_vault(&vault_id)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BoolWithSnapshot {
                    value: removed,
                    snapshot,
                })
            }
            Req::RefreshMultisigVaultBalance { vault_id } => {
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (bal, utxos) = pair
                    .onchain
                    .sync_multisig_vault(&vault_id)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::MultisigBalanceWithSnapshot {
                    balance_grains: bal,
                    utxo_count: utxos.len(),
                    snapshot,
                })
            }
            Req::ProposeMultisigPartialTx {
                vault_id,
                to_address,
                amount_grains,
                fee_rate,
            } => {
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (json, inspection) = pair
                    .onchain
                    .propose_multisig_partial_tx(&vault_id, &to_address, amount_grains, fee_rate)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::ProposedPartialTx {
                    json,
                    inspection: to_proto_partial_inspection(inspection),
                })
            }
            Req::InspectMultisigPartialTx { json } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let inspection = pair
                    .onchain
                    .inspect_partial_tx(&json)
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::PartialTxInspection {
                    inspection: to_proto_partial_inspection(inspection),
                })
            }
            Req::SignMultisigPartialTx { json } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let (signed_json, added_sigs, inspection) = pair
                    .onchain
                    .sign_partial_tx(&json)
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::SignedPartialTx {
                    json: signed_json,
                    added_sigs,
                    inspection: to_proto_partial_inspection(inspection),
                })
            }
            Req::MergeMultisigPartialTxs {
                base_json,
                other_json,
            } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let (merged_json, added_sigs, inspection) = pair
                    .onchain
                    .merge_partial_txs(&base_json, &other_json)
                    .map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::SignedPartialTx {
                    json: merged_json,
                    added_sigs,
                    inspection: to_proto_partial_inspection(inspection),
                })
            }
            Req::BroadcastMultisigPartialTx { json, fast_fluff } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let res = pair
                    .onchain
                    .finalize_and_broadcast_partial_tx(&json, fast_fluff)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::OnChainSendWithSnapshot {
                    result: to_proto_onchain_send(res),
                    snapshot,
                })
            }
            Req::VerifyObserverTipBatch {
                items,
                allow_onion_http,
                default_cors_proxy_url,
                cors_proxies,
            } => {
                let (verified_cms_hex, failed_keys) = self
                    .verify_observer_batch(
                        items,
                        allow_onion_http,
                        default_cors_proxy_url.as_deref(),
                        &cors_proxies,
                    )
                    .await;
                Ok(Resp::ObserverTipVerifyResult {
                    verified_cms_hex,
                    failed_keys,
                })
            }
        }
    }

    async fn verify_observer_batch(
        &mut self,
        items: Vec<proto::ObserverTipVerifyItem>,
        allow_onion: bool,
        default_cors_proxy: Option<&str>,
        cors_proxies: &BTreeMap<String, String>,
    ) -> (Vec<String>, Vec<String>) {
        type ObserverBucketKey = (String, String, u32, u32);
        type ObserverNoteEntry = (u32, Hash32, String);
        let mut by_bucket: BTreeMap<ObserverBucketKey, Vec<ObserverNoteEntry>> = BTreeMap::new();
        for item in items {
            let Ok(cm) = parse_hash32_hex(&item.cm_hex, "cm") else {
                continue;
            };
            let bucket = item.leaf_index / SUBTREE_BUCKET_SIZE;
            by_bucket
                .entry((item.fed_id_hex, item.gateway_url, item.tree_id, bucket))
                .or_default()
                .push((item.leaf_index, cm, item.cm_hex));
        }

        let mut verified_cms = Vec::new();
        let mut failed_keys = Vec::new();

        for ((fed_hex, raw_gateway, tree_id, bucket_index), notes) in by_bucket {
            let Ok(expected_fed_id) = parse_hash32_hex(&fed_hex, "fed_id") else {
                continue;
            };

            let (info, verified_urls) = match self.observer.fed_cache.get(&fed_hex).cloned() {
                Some(info) => {
                    let urls = resolve_canonical_guardian_urls(&info, allow_onion);
                    if urls.is_empty() {
                        continue;
                    }
                    (info, urls)
                }
                None => {
                    let Ok(canon) = validate_untrusted_gateway_url(
                        &raw_gateway,
                        GatewayUrlPolicy::strict_mainnet(allow_onion),
                    ) else {
                        failed_keys.push(fed_hex);
                        continue;
                    };
                    if self.transport.verify_untrusted_gateway_dns(&canon).await.is_err() {
                        failed_keys.push(fed_hex);
                        continue;
                    }
                    let info_url = build_observer_url(
                        &fed_hex,
                        &canon,
                        "/v1/info",
                        default_cors_proxy,
                        cors_proxies,
                    );
                    let Ok(resp) = self.transport.privacy_get(&info_url).await else {
                        failed_keys.push(fed_hex);
                        continue;
                    };
                    if !(200..300).contains(&resp.status) {
                        failed_keys.push(fed_hex);
                        continue;
                    }
                    let Ok(info) = serde_json::from_slice::<FederationInfo>(&resp.body) else {
                        failed_keys.push(fed_hex);
                        continue;
                    };
                    if info.network != Network::Mainnet
                        || info.federation_id != expected_fed_id
                        || verify_federation_info(&info).is_err()
                    {
                        failed_keys.push(fed_hex);
                        continue;
                    }
                    let urls = resolve_canonical_guardian_urls(&info, allow_onion);
                    let urls_to_use = if urls.is_empty() { vec![canon] } else { urls };
                    if self.observer.fed_cache.len() >= MAX_OBSERVER_FEDS
                        && !self.observer.fed_cache.contains_key(&fed_hex)
                        && let Some(evict) = self.observer.fed_order.pop_front()
                    {
                        self.observer.fed_cache.remove(&evict);
                    }
                    self.observer.fed_cache.insert(fed_hex.clone(), info.clone());
                    self.observer.fed_order.push_back(fed_hex.clone());
                    (info, urls_to_use)
                }
            };

            let cache_key = (fed_hex.clone(), tree_id, bucket_index);
            let cached_pair = self.observer.subtree_cache.get(&cache_key).cloned();
            let used_cached = cached_pair.is_some();

            let pair_opt = match cached_pair {
                Some(p) => Some(p),
                None => {
                    let fetched = fetch_verified_bucket_failover(
                        self.transport.as_ref(),
                        &fed_hex,
                        &verified_urls,
                        &info,
                        tree_id,
                        bucket_index,
                        default_cors_proxy,
                        cors_proxies,
                    )
                    .await;
                    if let Some((ref root, ref sub)) = fetched {
                        if self.observer.subtree_cache.len() >= MAX_OBSERVER_SUBTREES
                            && !self.observer.subtree_cache.contains_key(&cache_key)
                            && let Some(evict) = self.observer.subtree_order.pop_front()
                        {
                            self.observer.subtree_cache.remove(&evict);
                        }
                        self.observer
                            .subtree_cache
                            .insert(cache_key.clone(), (root.clone(), sub.clone()));
                        self.observer.subtree_order.push_back(cache_key.clone());
                    }
                    fetched
                }
            };

            let Some((root_resp, subtree_resp)) = pair_opt else {
                failed_keys.push(format!("{fed_hex}:{tree_id}:{bucket_index}"));
                continue;
            };

            let mut bucket_had_miss = false;
            for (leaf_index, cm, cm_hex) in &notes {
                if verify_and_extract_subtree_path(
                    &info,
                    &subtree_resp,
                    &root_resp,
                    *leaf_index,
                    cm,
                    None,
                    None,
                )
                .is_ok()
                {
                    verified_cms.push(cm_hex.clone());
                } else {
                    bucket_had_miss = true;
                }
            }

            if bucket_had_miss
                && used_cached
                && let Some((fresh_root, fresh_sub)) = fetch_verified_bucket_failover(
                    self.transport.as_ref(),
                    &fed_hex,
                    &verified_urls,
                    &info,
                    tree_id,
                    bucket_index,
                    default_cors_proxy,
                    cors_proxies,
                )
                .await
            {
                self.observer
                    .subtree_cache
                    .insert(cache_key.clone(), (fresh_root.clone(), fresh_sub.clone()));
                for (leaf_index, cm, cm_hex) in &notes {
                    if !verified_cms.contains(cm_hex)
                        && verify_and_extract_subtree_path(
                            &info,
                            &fresh_sub,
                            &fresh_root,
                            *leaf_index,
                            cm,
                            None,
                            None,
                        )
                        .is_ok()
                    {
                        verified_cms.push(cm_hex.clone());
                    }
                }
            }
        }

        (verified_cms, failed_keys)
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_verified_bucket_failover<T: ScrupleTransport>(
    transport: &T,
    fed_hex: &str,
    verified_urls: &[String],
    info: &FederationInfo,
    tree_id: u32,
    bucket_index: u32,
    default_cors_proxy: Option<&str>,
    cors_proxies: &BTreeMap<String, String>,
) -> Option<(MerkleRootResponse, MerkleSubtreeResponse)> {
    for base in verified_urls {
        let sub_url = build_observer_url(
            fed_hex,
            base,
            &format!("/v1/merkle/subtree/{tree_id}/{bucket_index}"),
            default_cors_proxy,
            cors_proxies,
        );
        let root_url = build_observer_url(
            fed_hex,
            base,
            &format!("/v1/merkle/root/{tree_id}"),
            default_cors_proxy,
            cors_proxies,
        );
        let Ok(sub_resp) = transport.privacy_get(&sub_url).await else {
            continue;
        };
        if !(200..300).contains(&sub_resp.status) {
            continue;
        }
        let Ok(subtree) = serde_json::from_slice::<MerkleSubtreeResponse>(&sub_resp.body) else {
            continue;
        };
        if subtree.tree_id != tree_id || subtree.bucket_index != bucket_index {
            continue;
        }
        let Ok(root_resp) = transport.privacy_get(&root_url).await else {
            continue;
        };
        if !(200..300).contains(&root_resp.status) {
            continue;
        }
        let Ok(root) = serde_json::from_slice::<MerkleRootResponse>(&root_resp.body) else {
            continue;
        };
        let require_active = tree_id == info.trees.active_tree_id;
        if verify_merkle_root_response(info, &root, Some(tree_id), require_active, None, None)
            .is_err()
        {
            continue;
        }
        if subtree.anchor_root != root.anchor_root {
            let Ok(sub_resp2) = transport.privacy_get(&sub_url).await else {
                continue;
            };
            if !(200..300).contains(&sub_resp2.status) {
                continue;
            }
            let Ok(subtree2) = serde_json::from_slice::<MerkleSubtreeResponse>(&sub_resp2.body) else {
                continue;
            };
            if subtree2.tree_id != tree_id
                || subtree2.bucket_index != bucket_index
                || subtree2.anchor_root != root.anchor_root
            {
                continue;
            }
            return Some((root, subtree2));
        }
        return Some((root, subtree));
    }
    None
}

async fn verify_l1_stateless<T: ScrupleTransport>(
    transport: Arc<T>,
    electrum_url: String,
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
    min_timestamp_secs: Option<i64>,
    excluded_txids: &[String],
) -> Result<Option<proto::L1PaymentVerification>, proto::ScrupleError> {
    let trimmed_txid = txid.trim().to_ascii_lowercase();
    if excluded_txids
        .iter()
        .any(|seen| seen.trim().eq_ignore_ascii_case(&trimmed_txid))
    {
        return Err(proto::ScrupleError::InvalidArgument(format!(
            "Transaction {trimmed_txid} is already linked to another order or trade"
        )));
    }

    let client = ElectrumClient::new(electrum_url, Some(Network::Mainnet), transport);
    let tip = client
        .get_chain_info()
        .await
        .map_err(to_proto_error)?;
    let (expected_hrp, expected_ver, expected_hash) =
        nostrblue_protocol::scruple_tips::parse_scruple_l1_address(expected_address)
            .map_err(proto::ScrupleError::InvalidArgument)?;
    if expected_hrp != "xsl" {
        return Err(proto::ScrupleError::InvalidArgument(format!(
            "Unsupported Scruple network address '{expected_hrp}' (mainnet xsl1... required)"
        )));
    }
    let expected_hash_hex = hex::encode(expected_hash);

    let verbose_opt = client
        .get_transaction_verbose(&trimmed_txid)
        .await
        .map_err(to_proto_error)?;

    let (
        actual_txid,
        paid_grains,
        confirmed,
        confirmations,
        block_height,
        block_hash,
        tx_ts,
        double_spend_detected,
    ) = if let Some(vtx) = verbose_opt {
        let raw_hex = match vtx.hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(h) => h.to_string(),
            None => client
                .get_raw_transaction(&trimmed_txid)
                .await
                .map_err(to_proto_error)?
                .ok_or_else(|| {
                    proto::ScrupleError::InvalidResponse(format!(
                        "Electrum verbose response for {trimmed_txid} omitted raw tx hex and raw fetch returned None"
                    ))
                })?,
        };
        let raw_bytes = hex::decode(raw_hex.trim())
            .map_err(|e| proto::ScrupleError::InvalidResponse(format!("invalid tx hex: {e}")))?;
        let tx = Transaction::from_bytes(&raw_bytes)
            .map_err(proto::ScrupleError::InvalidResponse)?;
        let actual_txid = hex::encode(tx.txid());
        if !actual_txid.eq_ignore_ascii_case(&trimmed_txid) {
            return Err(proto::ScrupleError::InvalidResponse(
                "fetched raw transaction txid does not match requested txid".into(),
            ));
        }
        let paid: u64 = tx
            .outputs
            .iter()
            .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
            .map(|o| o.amount)
            .try_fold(0u64, u64::checked_add)
            .ok_or_else(|| proto::ScrupleError::InvalidResponse("output amount overflow".into()))?;
        (
            actual_txid,
            paid,
            vtx.confirmations > 0,
            vtx.confirmations,
            vtx.block_height,
            vtx.block_hash,
            vtx.timestamp,
            vtx.double_spend_detected,
        )
    } else {
        let Some(raw_hex) = client
            .get_raw_transaction(&trimmed_txid)
            .await
            .map_err(to_proto_error)?
        else {
            return Ok(None);
        };
        let raw_bytes = hex::decode(raw_hex.trim())
            .map_err(|e| proto::ScrupleError::InvalidResponse(format!("invalid tx hex: {e}")))?;
        let tx = Transaction::from_bytes(&raw_bytes)
            .map_err(proto::ScrupleError::InvalidResponse)?;
        let actual_txid = hex::encode(tx.txid());
        if !actual_txid.eq_ignore_ascii_case(&trimmed_txid) {
            return Err(proto::ScrupleError::InvalidResponse(
                "fetched raw transaction txid does not match requested txid".into(),
            ));
        }
        let paid_grains: u64 = tx
            .outputs
            .iter()
            .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
            .map(|o| o.amount)
            .try_fold(0u64, u64::checked_add)
            .ok_or_else(|| proto::ScrupleError::InvalidResponse("output amount overflow".into()))?;
        let hist = client
            .get_address_history(&[expected_hash_hex], 50, 0)
            .await
            .map_err(|e| proto::ScrupleError::Transport(format!("failed to fetch address history: {e}")))?;
        let entry = hist
            .iter()
            .find(|h| h.txid.eq_ignore_ascii_case(&actual_txid));
        let confirmed = entry.map(|h| h.confirmed).unwrap_or(false);
        let block_height = entry.and_then(|h| h.height).filter(|&bh| bh > 0);
        let tx_ts = entry
            .and_then(|h| h.timestamp)
            .and_then(|t| i64::try_from(t).ok());
        let confirmations = if let Some(bh) = block_height {
            if tip.height < bh {
                return Err(proto::ScrupleError::Transport(format!(
                    "Electrum tip height ({}) is behind confirmed transaction block height ({bh})",
                    tip.height
                )));
            }
            tip.height
                .saturating_sub(bh)
                .saturating_add(1)
                .min(u64::from(u32::MAX)) as u32
        } else {
            0
        };
        let double_spend_detected = if confirmed {
            false
        } else {
            let dsps = client
                .get_double_spend_proofs()
                .await
                .map_err(|e| proto::ScrupleError::Transport(format!("failed to check 0-conf double-spend proofs: {e}")))?;
            dsps.iter().any(|d| {
                d.original_txid.eq_ignore_ascii_case(&actual_txid)
                    || d.conflicting_txid
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(&actual_txid))
            })
        };
        (
            actual_txid,
            paid_grains,
            confirmed,
            confirmations,
            block_height,
            None,
            tx_ts,
            double_spend_detected,
        )
    };

    if let (Some(min_ts), Some(ts)) = (min_timestamp_secs, tx_ts)
        && min_ts > 0
        && ts > 0
        && ts < min_ts.saturating_sub(600)
    {
        return Err(proto::ScrupleError::InvalidArgument(format!(
            "Transaction {actual_txid} predates order creation timestamp (replay rejected)"
        )));
    }

    if paid_grains < min_amount_grains {
        return Ok(None);
    }

    let mut spv_merkle_verified = false;
    if confirmed {
        let bh = block_height.ok_or_else(|| {
            proto::ScrupleError::InvalidResponse(format!(
                "Confirmed transaction {actual_txid} missing block_height for SPV Merkle verification"
            ))
        })?;
        let proof = client
            .get_transaction_merkle(&actual_txid, bh)
            .await
            .map_err(|e| proto::ScrupleError::Transport(format!("SPV Merkle proof fetch failed: {e}")))?;
        let header = client
            .get_block_header(bh)
            .await
            .map_err(|e| proto::ScrupleError::Transport(format!("SPV block header fetch failed: {e}")))?;
        header
            .verify_integrity()
            .map_err(|e| proto::ScrupleError::InvalidResponse(format!("SPV block header integrity check failed: {e}")))?;
        if let Some(ref expected_bh) = block_hash
            && !expected_bh.trim().is_empty()
            && !header.hash.eq_ignore_ascii_case(expected_bh.trim())
        {
            return Err(proto::ScrupleError::InvalidResponse(format!(
                "SPV header hash mismatch at height {bh}"
            )));
        }
        if bh > 0 {
            let parent = client
                .get_block_header(bh - 1)
                .await
                .map_err(|e| proto::ScrupleError::Transport(format!("SPV parent header fetch failed: {e}")))?;
            parent
                .verify_integrity()
                .map_err(|e| proto::ScrupleError::InvalidResponse(format!("SPV parent header integrity check failed: {e}")))?;
            if !header.prev_hash.eq_ignore_ascii_case(parent.hash.trim()) {
                return Err(proto::ScrupleError::InvalidResponse(format!(
                    "SPV header chain linkage broken between heights {} and {bh}",
                    bh - 1
                )));
            }
        }
        if !verify_tx_merkle_inclusion(&actual_txid, &proof, &header.merkle_root) {
            return Err(proto::ScrupleError::InvalidResponse(format!(
                "SPV dual-root Merkle inclusion proof failed for tx {actual_txid} at height {bh}"
            )));
        }
        spv_merkle_verified = true;
    }

    Ok(Some(proto::L1PaymentVerification {
        txid: actual_txid,
        paid_grains,
        confirmed,
        confirmations,
        block_height,
        double_spend_detected,
        spv_merkle_verified,
    }))
}

/// Project both active Scruple engines into a single secret-free UI snapshot.
pub fn project_snapshot<T, S, P, C>(
    owner_pubkey: &str,
    ecash: &ScrupleEcashEngine<T, S, P, C>,
    onchain: &mut ScrupleOnChainEngine<T, S, C>,
) -> proto::ScrupleProjectedSnapshot
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    let feds_raw = ecash.balances();
    let mut max_quotes: BTreeMap<String, proto::FedMaxQuotes> = BTreeMap::new();
    for fed in &feds_raw {
        if let Ok(fid) = parse_hash32_hex(&fed.federation_id, "federation ID") {
            max_quotes.insert(
                fed.federation_id.clone(),
                proto::FedMaxQuotes {
                    send_max: to_proto_max_quote(ecash.max_sendable_quote(&fid)),
                    withdraw_batched_max: to_proto_max_quote(
                        ecash.max_withdrawable_quote(&fid, MeltSpeed::Batched),
                    ),
                    withdraw_immediate_max: to_proto_max_quote(
                        ecash.max_withdrawable_quote(&fid, MeltSpeed::Immediate),
                    ),
                },
            );
        }
    }
    let federations: Vec<proto::FederationBalance> =
        feds_raw.into_iter().map(to_proto_fed_balance).collect();

    let ecash_history: Vec<proto::EcashTxRecord> = ecash
        .state()
        .tx_history
        .iter()
        .cloned()
        .map(to_proto_tx_record)
        .collect();

    let pending_mint_quotes: Vec<proto::PendingMintQuoteSnapshot> = ecash
        .state()
        .pending_mint_quotes
        .values()
        .map(|pq| proto::PendingMintQuoteSnapshot {
            fed_id: hex::encode(pq.fed_id),
            quote: to_proto_mint_quote(pq.quote.clone()),
            created_at: pq.created_at,
        })
        .collect();

    let pending_melts: Vec<proto::PendingMeltSnapshot> = ecash
        .state()
        .pending_melts
        .values()
        .map(|m| proto::PendingMeltSnapshot {
            quote_id: m.quote_id.clone(),
            fed_id: hex::encode(m.fed_id),
            target_address: m.target_address.clone(),
            amount_grains: m.amount_grains,
            fee_reserve_grains: m.fee_reserve_grains,
            state: to_proto_melt_state(m.state),
            submitted: m.submitted,
            l1_txid: m.l1_txid.map(hex::encode),
            created_at: m.created_at,
        })
        .collect();

    let pending_sends: Vec<proto::PendingSendSnapshot> = ecash
        .state()
        .pending_sends
        .values()
        .map(|s| proto::PendingSendSnapshot {
            request_id: s.request_id.clone(),
            fed_id: hex::encode(s.fed_id),
            amount_grains: if s.recipient_amount > 0 {
                s.recipient_amount
            } else {
                s.change_amount
            },
            fee_grains: s.fee_grains,
            memo: s.memo.clone(),
            is_migration: s.is_migration,
            is_consolidation: s.is_consolidation,
        })
        .collect();

    let outgoing_tokens: Vec<proto::OutgoingTokenSnapshot> = ecash
        .state()
        .outgoing_tokens
        .iter()
        .map(|t| proto::OutgoingTokenSnapshot {
            id: t.id.clone(),
            fed_id: hex::encode(t.fed_id),
            amount_grains: t.amount_grains,
            fee_grains: t.fee_grains,
            memo: t.memo.clone(),
            created_at: t.created_at,
            status: to_proto_outgoing_status(t.status),
        })
        .collect();

    let unsent_tips: Vec<proto::UnsentScrupleTipSnapshot> = ecash
        .stored_unsent_tips()
        .iter()
        .map(|u| proto::UnsentScrupleTipSnapshot {
            id: u.id.clone(),
            recipient_pubkey: u.recipient_pubkey.clone(),
            fed_id: u.fed_id.clone(),
            amount_grains: u.amount_grains,
            comment: u.comment.clone(),
            locktime: u.locktime,
            created_at: u.created_at,
            last_error: u.last_error.clone(),
            target_event_id: u.target_event_id.clone(),
            target_coordinate: u.target_coordinate.clone(),
            target_kind: u.target_kind,
        })
        .collect();

    let scruplepay_connector = ecash.scruplepay_merchant_connector().map(|c| {
        proto::ScruplePayMerchantSummary {
            base_url: c.base_url.clone(),
            store_id: c.store_id.clone(),
            store_name: c.store_name.clone(),
        }
    });

    let (l1_next_receive_hwm, l1_next_change_hwm) = onchain.l1_index_hwms();

    proto::ScrupleProjectedSnapshot {
        owner_pubkey: owner_pubkey.to_string(),
        federations,
        ecash_history,
        pending_mint_quotes,
        pending_melts,
        pending_sends,
        has_pending_receives: !ecash.state().pending_receives.is_empty(),
        outgoing_tokens,
        max_quotes,
        l1_balance: to_proto_l1_bal(onchain.balances()),
        current_l1_address: onchain.current_receive_address().address,
        l1_utxos: onchain.state().utxos.iter().cloned().map(to_proto_utxo).collect(),
        l1_frozen_outpoints: onchain.state().frozen_outpoints.iter().cloned().collect(),
        l1_pending_txs: onchain
            .state()
            .pending_outgoing
            .values()
            .filter(|p| p.status.locks_inputs())
            .cloned()
            .map(to_proto_pending_tx)
            .collect(),
        l1_dsproofs: onchain
            .state()
            .dsproofs
            .iter()
            .cloned()
            .map(to_proto_dsproof)
            .collect(),
        l1_network_dsproof_count: onchain.state().network_dsproof_count,
        l1_fee_presets: to_proto_fee_presets(onchain.state().fee_presets),
        l1_utxo_labels: onchain.state().utxo_labels.clone(),
        l1_address_labels: onchain.state().address_labels.clone(),
        l1_multisig_vaults: onchain
            .multisig_vault_summaries()
            .into_iter()
            .map(to_proto_vault_summary)
            .collect(),
        my_multisig_pubkey_hex: onchain.my_multisig_pubkey_hex(0),
        l1_chain_height: onchain
            .state()
            .chain_tip
            .as_ref()
            .map(|t| t.height)
            .unwrap_or(0),
        l1_history: onchain
            .state()
            .history
            .iter()
            .cloned()
            .map(to_proto_history)
            .collect(),
        tip_sqisign_pk: ecash.user_lock_pubkey_hex(),
        all_tip_sqisign_pks: ecash.all_user_lock_pubkeys_hex(),
        unsent_tips,
        scruplepay_connector,
        last_sync_secs: onchain.state().last_sync_secs,
        ecash_counter_hwm: ecash.ecash_counter_hwms(),
        mint_claim_counter_hwm: ecash.mint_claim_counter_hwms(),
        l1_next_receive_hwm,
        l1_next_change_hwm,
        subseed_index: ecash.subseed_index(),
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use scruple_cash_core::{
        CompactNote, HtlcLock, LockDescriptor, P2pkLock, TokenV1, SUITE_PQ_STARK_BLAKE3,
        TOKEN_VERSION_V1,
    };

    #[test]
    fn protocol_genesis_hash_matches_consensus_bit_for_bit() {
        assert_eq!(
            proto::expected_genesis_hash(proto::Network::Mainnet),
            crate::onchain::expected_genesis_hash(Network::Mainnet)
        );
        assert_eq!(
            proto::expected_genesis_hash(proto::Network::Testnet),
            crate::onchain::expected_genesis_hash(Network::Testnet)
        );
        assert_eq!(
            proto::expected_genesis_hash(proto::Network::Devnet),
            crate::onchain::expected_genesis_hash(Network::Devnet)
        );
    }

    #[test]
    fn protocol_nullifier_matches_core_bit_for_bit() {
        let fed = [0x11u8; 32];
        let cm = [0x22u8; 32];
        let secret = [0x33u8; 32];
        assert_eq!(
            proto::compute_nullifier(&fed, 7, &cm, &secret),
            crate::compute_nullifier(&fed, 7, &cm, &secret)
        );
    }

    #[test]
    fn protocol_offline_token_decode_matches_core_for_bearer_p2pk_and_htlc() {
        let fed = [0x55u8; 32];
        let p2pk = LockDescriptor::P2pk(P2pkLock {
            receiver_pk: [0x12u8; PK_LEN],
            locktime: 1_750_000_000,
            refund_pk: [0x34u8; PK_LEN],
        });
        let htlc = LockDescriptor::Htlc(HtlcLock {
            htlc_digest: [0x99u8; 32],
            receiver_pk: [0x56u8; PK_LEN],
            locktime: 1_850_000_000,
            refund_pk: [0x78u8; PK_LEN],
        });
        let tok = TokenV1 {
            version: TOKEN_VERSION_V1,
            suite_id: SUITE_PQ_STARK_BLAKE3,
            fed_id: fed,
            gateway_url: "https://scruple.grownostr.org".into(),
            memo: "parity".into(),
            notes: vec![
                CompactNote {
                    tree_id: 0,
                    leaf_index: 1,
                    amount: 1000,
                    secret: [0xa1; 32],
                    lock_desc: None,
                },
                CompactNote {
                    tree_id: 0,
                    leaf_index: 2,
                    amount: 2000,
                    secret: [0xa2; 32],
                    lock_desc: Some(p2pk.to_bytes()),
                },
                CompactNote {
                    tree_id: 1,
                    leaf_index: 3,
                    amount: 3000,
                    secret: [0xa3; 32],
                    lock_desc: Some(htlc.to_bytes()),
                },
            ],
        }
        .encode_string()
        .unwrap();

        let core_dec = crate::ecash::decode_token_offline(&tok).unwrap();
        let proto_dec = proto::decode_token_offline(&tok).unwrap();
        assert_eq!(
            serde_json::to_value(&core_dec).unwrap(),
            serde_json::to_value(&proto_dec).unwrap()
        );

        // Also check our pure encoder produces byte-identical TokenV1 output!
        let re_encoded = proto::encode_scash_token_v1(
            fed,
            "https://scruple.grownostr.org",
            "parity",
            &[
                proto::CompactNoteInput {
                    tree_id: 0,
                    leaf_index: 1,
                    amount: 1000,
                    secret: [0xa1; 32],
                    lock_desc: None,
                },
                proto::CompactNoteInput {
                    tree_id: 0,
                    leaf_index: 2,
                    amount: 2000,
                    secret: [0xa2; 32],
                    lock_desc: Some(proto::encode_p2pk_lock_bytes(
                        &[0x12u8; PK_LEN],
                        1_750_000_000,
                        &[0x34u8; PK_LEN],
                    )),
                },
                proto::CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 3,
                    amount: 3000,
                    secret: [0xa3; 32],
                    lock_desc: Some(htlc.to_bytes()),
                },
            ],
        )
        .unwrap();
        assert_eq!(tok, re_encoded);
    }
}
