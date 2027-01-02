//! Unified `ScrupleEngineHost` request dispatcher shared between native in-process
//! execution (`scruple_native`) and the lazy Web Worker WASM sidecar (`crates/scruple-wasm`).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use nostrblue_protocol::nips::scruple_multisig_qr as msqr;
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
use crate::onchain::multisig_qr::{
    cosign_request_from_partial_tx, create_signed_key_share, create_signed_pairing_response,
    final_payload_from_multisig_vault, multisig_vault_from_final_payload, onchain_role_from_proto,
    partial_tx_from_cosign_request, proto_network_from_core, validate_final_vault_pubkeys,
    verify_key_share_compat, verify_pairing_response_compat, EphemeralBackupKey,
};
use crate::onchain::{
    AddressHistoryEntry, DoubleSpendProofSummary, ElectrumClient, FeeRatePresets, L1BalanceSummary,
    L1FeeEstimate, L1PaymentVerification, MultisigVault, MultisigVaultSummary, OnChainSendResult,
    OutPoint, PartialTx, PartialTxInspection, PartialTxOutputInspection, PartialTxSigProgress,
    PendingBroadcastTx, PendingTxStatus, ScrupleOnChainEngine, SpendableUtxo, Transaction,
    verify_tx_merkle_inclusion,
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
        supported_lock_tags: b.supported_lock_tags,
        htlc_preimage_disclosure: b.htlc_preimage_disclosure,
        synced_epoch_timestamp: b.synced_epoch_timestamp,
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
        outgoing_id: r.outgoing_id,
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
        unclaimed_sent_tokens_restored: r.unclaimed_sent_tokens_restored,
        unclaimed_sent_grains: r.unclaimed_sent_grains,
        next_counters: r.next_counters,
    }
}

fn to_proto_unsent_tip(mut r: StoredUnsentTipRecord) -> proto::StoredUnsentTipRecord {
    proto::StoredUnsentTipRecord {
        id: std::mem::take(&mut r.id),
        recipient_pubkey: std::mem::take(&mut r.recipient_pubkey),
        fed_id: std::mem::take(&mut r.fed_id),
        amount_grains: r.amount_grains,
        comment: std::mem::take(&mut r.comment),
        token: std::mem::take(&mut r.token),
        salt_hex: std::mem::take(&mut r.salt_hex),
        gateway_url: std::mem::take(&mut r.gateway_url),
        locktime: r.locktime,
        anonymous: r.anonymous,
        created_at: r.created_at,
        last_error: std::mem::take(&mut r.last_error),
        target_event_id: std::mem::take(&mut r.target_event_id),
        target_coordinate: std::mem::take(&mut r.target_coordinate),
        target_kind: r.target_kind,
    }
}

fn from_proto_unsent_tip(mut r: proto::StoredUnsentTipRecord) -> StoredUnsentTipRecord {
    StoredUnsentTipRecord {
        id: std::mem::take(&mut r.id),
        recipient_pubkey: std::mem::take(&mut r.recipient_pubkey),
        fed_id: std::mem::take(&mut r.fed_id),
        amount_grains: r.amount_grains,
        comment: std::mem::take(&mut r.comment),
        token: std::mem::take(&mut r.token),
        salt_hex: std::mem::take(&mut r.salt_hex),
        gateway_url: std::mem::take(&mut r.gateway_url),
        locktime: r.locktime,
        anonymous: r.anonymous,
        created_at: r.created_at,
        last_error: std::mem::take(&mut r.last_error),
        target_event_id: std::mem::take(&mut r.target_event_id),
        target_coordinate: std::mem::take(&mut r.target_coordinate),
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
    fed_cache: HashMap<String, (FederationInfo, Vec<String>)>,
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

enum CompartmentSeedMode<'a> {
    Root {
        mnemonic: &'a str,
    },
    DerivedSubSeed {
        mnemonic: &'a str,
        subseed_index: u32,
    },
    ImportedSubSeedToken {
        token: &'a str,
    },
}

struct ResolvedCompartment<'a> {
    seed_mode: CompartmentSeedMode<'a>,
    keys: proto::ScrupleVaultKeySet,
}

fn resolve_compartment<'a>(
    owner_pubkey: &str,
    mnemonic: &'a str,
    subseed_index: Option<u32>,
    subseed_token: Option<&'a str>,
    storage_namespace: Option<&str>,
) -> Result<ResolvedCompartment<'a>, proto::ScrupleError> {
    // Do NOT trim `subseed_token`: SIP-0003 §3.4 strictly rejects surrounding whitespace.
    let active_token = subseed_token.filter(|s| !s.is_empty());
    let explicit_ns = proto::validate_storage_namespace(storage_namespace)?;

    if active_token.is_some() && subseed_index.is_some() {
        return Err(proto::ScrupleError::InvalidArgument(
            "cannot specify both subseed_index and subseed_token".into(),
        ));
    }

    if let Some(tok) = active_token {
        let (idx, _) = decode_sip0003_sub_seed_token(tok).map_err(to_proto_error)?;
        let effective_ns = explicit_ns.unwrap_or_else(|| format!("sub{idx}"));
        let keys = proto::scruple_vault_keys(owner_pubkey, Some(&effective_ns))?;
        return Ok(ResolvedCompartment {
            seed_mode: CompartmentSeedMode::ImportedSubSeedToken { token: tok },
            keys,
        });
    }

    if let Some(idx) = subseed_index {
        if idx == 0 {
            return Err(proto::ScrupleError::InvalidArgument(
                "SIP-0003 subseed_index must be >= 1".into(),
            ));
        }
        let effective_ns = explicit_ns.unwrap_or_else(|| format!("sub{idx}"));
        let keys = proto::scruple_vault_keys(owner_pubkey, Some(&effective_ns))?;
        return Ok(ResolvedCompartment {
            seed_mode: CompartmentSeedMode::DerivedSubSeed {
                mnemonic,
                subseed_index: idx,
            },
            keys,
        });
    }

    if explicit_ns.is_some() {
        return Err(proto::ScrupleError::InvalidArgument(
            "storage_namespace cannot be set for the primary root wallet compartment".into(),
        ));
    }
    let keys = proto::scruple_vault_keys(owner_pubkey, None)?;
    Ok(ResolvedCompartment {
        seed_mode: CompartmentSeedMode::Root { mnemonic },
        keys,
    })
}

async fn open_ecash_for_compartment<T, S, P, C>(
    seed_mode: &CompartmentSeedMode<'_>,
    storage_key: String,
    transport: Arc<T>,
    storage: Arc<S>,
    prover: Arc<P>,
    clock: Arc<C>,
) -> crate::error::ScrupleResult<ScrupleEcashEngine<T, S, P, C>>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    match seed_mode {
        CompartmentSeedMode::Root { mnemonic } => {
            ScrupleEcashEngine::open_from_mnemonic(
                mnemonic,
                Network::Mainnet,
                storage_key,
                transport,
                storage,
                prover,
                clock,
            )
            .await
        }
        CompartmentSeedMode::DerivedSubSeed {
            mnemonic,
            subseed_index,
        } => {
            ScrupleEcashEngine::open_from_mnemonic_with_subseed(
                mnemonic,
                Some(*subseed_index),
                Network::Mainnet,
                storage_key,
                transport,
                storage,
                prover,
                clock,
            )
            .await
        }
        CompartmentSeedMode::ImportedSubSeedToken { token } => {
            ScrupleEcashEngine::open_from_sub_seed_token(
                token,
                Network::Mainnet,
                storage_key,
                transport,
                storage,
                prover,
                clock,
            )
            .await
        }
    }
}

async fn open_onchain_for_compartment<T, S, C>(
    seed_mode: &CompartmentSeedMode<'_>,
    storage_key: String,
    electrum_url: Option<&str>,
    transport: Arc<T>,
    storage: Arc<S>,
    clock: Arc<C>,
) -> crate::error::ScrupleResult<ScrupleOnChainEngine<T, S, C>>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    match seed_mode {
        CompartmentSeedMode::Root { mnemonic } => {
            ScrupleOnChainEngine::open_from_mnemonic(
                mnemonic,
                Network::Mainnet,
                storage_key,
                electrum_url,
                transport,
                storage,
                clock,
            )
            .await
        }
        CompartmentSeedMode::DerivedSubSeed {
            mnemonic,
            subseed_index,
        } => {
            ScrupleOnChainEngine::open_from_mnemonic_with_subseed(
                mnemonic,
                Some(*subseed_index),
                Network::Mainnet,
                storage_key,
                electrum_url,
                transport,
                storage,
                clock,
            )
            .await
        }
        CompartmentSeedMode::ImportedSubSeedToken { token } => {
            ScrupleOnChainEngine::open_from_sub_seed_token(
                token,
                Network::Mainnet,
                storage_key,
                electrum_url,
                transport,
                storage,
                clock,
            )
            .await
        }
    }
}

struct ActiveEngines<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    C: ScrupleClock,
{
    owner_pubkey: String,
    storage_namespace: Option<String>,
    is_imported_subseed: bool,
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
    electrum_transport: Arc<T>,
    storage: Arc<S>,
    prover: Arc<P>,
    clock: Arc<C>,
    active: Option<ActiveEngines<T, S, P, C>>,
    observer: ObserverCache,
    /// Strictly volatile RAM-only paper-backup keys created during local multisig vault setup.
    /// Zeroized on drop, cleared on `Shutdown`/`clear_active`/`ClearEphemeralBackupKeys`.
    ephemeral_backups: Vec<EphemeralBackupKey>,
}

impl<T, S, P, C> ScrupleEngineHost<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    pub fn new(transport: Arc<T>, storage: Arc<S>, prover: Arc<P>, clock: Arc<C>) -> Self {
        let electrum_transport = Arc::clone(&transport);
        Self::new_with_electrum_transport(transport, electrum_transport, storage, prover, clock)
    }

    /// Construct a host with distinct transports for untrusted eCash/observer gateways
    /// (blocking loopback SSRF unconditionally) and user-configured L1 Electrum JSON-RPC
    /// servers (permitting self-hosted local `scruple-electrum` nodes).
    pub fn new_with_electrum_transport(
        ecash_transport: Arc<T>,
        electrum_transport: Arc<T>,
        storage: Arc<S>,
        prover: Arc<P>,
        clock: Arc<C>,
    ) -> Self {
        Self {
            transport: ecash_transport,
            electrum_transport,
            storage,
            prover,
            clock,
            active: None,
            observer: ObserverCache::default(),
            ephemeral_backups: Vec::new(),
        }
    }

    pub fn clear_active(&mut self) {
        self.active = None;
        self.observer.clear();
        self.ephemeral_backups.clear();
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
        // Heap-box the reload future so the 60+ `ensure_fresh().await` call
        // sites inside `dispatch_inner` only store a single pointer in the
        // outer state machine instead of 60 inline reload frames.
        Box::pin(self.ensure_fresh_inner()).await
    }

    async fn ensure_fresh_inner(&mut self) -> Result<(), proto::ScrupleError> {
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
        Some(Box::new(project_snapshot_with_compartment(
            &pair.owner_pubkey,
            &pair.ecash,
            &mut pair.onchain,
            pair.storage_namespace.clone(),
            pair.is_imported_subseed,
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
        match Box::pin(self.dispatch_inner(req, &mut on_label)).await {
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
                storage_namespace,
            } => {
                let owner_pubkey = owner_pubkey.trim().to_ascii_lowercase();
                let compartment = resolve_compartment(
                    &owner_pubkey,
                    &mnemonic,
                    subseed_index,
                    subseed_token.as_deref(),
                    storage_namespace.as_deref(),
                )
                .map_err(|e| (e, false))?;

                self.storage.reconcile_orphaned_restore_staging(&owner_pubkey).await;

                let mut ecash = open_ecash_for_compartment(
                    &compartment.seed_mode,
                    compartment.keys.ecash_key.clone(),
                    Arc::clone(&self.transport),
                    Arc::clone(&self.storage),
                    Arc::clone(&self.prover),
                    Arc::clone(&self.clock),
                )
                .await
                .map_err(|e| (to_proto_error(e), false))?;

                let mut onchain = open_onchain_for_compartment(
                    &compartment.seed_mode,
                    compartment.keys.l1_key.clone(),
                    Some(&electrum_url),
                    Arc::clone(&self.electrum_transport),
                    Arc::clone(&self.storage),
                    Arc::clone(&self.clock),
                )
                .await
                .map_err(|e| (to_proto_error(e), false))?;

                let fresh_ecash_device = !ecash.had_existing_vault();
                let mut migrated_legacy = false;
                if !ecash.is_sub_seed() && !legacy_unsent_tips.is_empty() {
                    let converted: Vec<StoredUnsentTipRecord> = legacy_unsent_tips
                        .into_iter()
                        .map(from_proto_unsent_tip)
                        .collect();
                    if ecash.migrate_legacy_unsent_tips(converted).await.is_ok() {
                        migrated_legacy = true;
                    }
                }

                // Only apply shared NIP-78 root-seed eCash & L1 counter HWMs on primary root-seed
                // vaults; isolated SIP-0003 sub-seed compartments own an independent key/counter space.
                if !ecash.is_sub_seed() {
                    let _ = ecash
                        .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                        .await;
                }
                if !onchain.is_sub_seed() {
                    let _ = onchain
                        .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                        .await;
                }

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
                if !onchain.is_sub_seed() {
                    let _ = onchain
                        .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                        .await;
                }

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

                let active_ns = compartment.keys.storage_namespace;
                let is_imported = matches!(
                    compartment.seed_mode,
                    CompartmentSeedMode::ImportedSubSeedToken { .. }
                );
                let snapshot = Box::new(project_snapshot_with_compartment(
                    &owner_pubkey,
                    &ecash,
                    &mut onchain,
                    active_ns.clone(),
                    is_imported,
                ));
                self.active = Some(ActiveEngines {
                    owner_pubkey,
                    storage_namespace: active_ns,
                    is_imported_subseed: is_imported,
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                if let Some(ref mut pair) = self.active {
                    pair.ecash.set_allow_onion_http(allow_onion_http);
                    let _ = pair.ecash.set_default_cors_proxy(default_cors_proxy_url);
                    if !pair.ecash.is_sub_seed() {
                        let _ = pair
                            .ecash
                            .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                            .await;
                    }
                    if !pair.onchain.is_sub_seed() {
                        let _ = pair
                            .onchain
                            .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                            .await;
                    }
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                    let (digest_hex, hash_alg) = decoded
                        .notes
                        .first()
                        .and_then(|n| match &n.lock {
                            DecodedLock::Htlc {
                                htlc_digest_hex, ..
                            } => Some((htlc_digest_hex.clone(), proto::HtlcHashAlgorithm::Blake3)),
                            DecodedLock::HtlcSha256 {
                                htlc_digest_hex, ..
                            } => Some((htlc_digest_hex.clone(), proto::HtlcHashAlgorithm::Sha256)),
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
                    *pair
                        .ecash
                        .find_htlc_preimage_for_alg(&digest_hex, hash_alg)
                        .ok_or_else(|| {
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
            Req::DismissOutgoingToken { outgoing_id } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let removed = pair
                    .ecash
                    .dismiss_outgoing(&outgoing_id)
                    .await
                    .map_err(|e| (to_proto_error(e), true))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BoolWithSnapshot {
                    value: removed,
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
                subseed_token,
                storage_namespace,
            } => {
                let owner_pk = owner_pubkey.trim().to_ascii_lowercase();
                let compartment = resolve_compartment(
                    &owner_pk,
                    &mnemonic,
                    subseed_index,
                    subseed_token.as_deref(),
                    storage_namespace.as_deref(),
                )
                .map_err(|e| (e, false))?;

                let (existing_urls, existing_unsent_tips, existing_cors_proxies, existing_connector) =
                    if let Some(pair) = self.active.as_ref().filter(|p| {
                        p.owner_pubkey == owner_pk
                            && p.storage_namespace == compartment.keys.storage_namespace
                    }) {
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

                let ecash_live_key = compartment.keys.ecash_key.clone();
                let onchain_live_key = compartment.keys.l1_key.clone();
                let ecash_stage_key = compartment.keys.ecash_stage_key.clone();
                let onchain_stage_key = compartment.keys.l1_stage_key.clone();

                self.storage
                    .cleanup_staged_restore_blobs(&owner_pk, &ecash_stage_key, &onchain_stage_key)
                    .await;

                let mut mints_scanned = 0usize;
                let mut mints_failed: Vec<(String, String)> = Vec::new();
                let mut ecash_notes_restored = 0usize;
                let mut ecash_grains_restored = 0u64;
                let mut warnings: Vec<String> = Vec::new();

                let mut staged_ecash = open_ecash_for_compartment(
                    &compartment.seed_mode,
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

                let mut staged_onchain = open_onchain_for_compartment(
                    &compartment.seed_mode,
                    onchain_stage_key.clone(),
                    Some(&electrum_url),
                    Arc::clone(&self.electrum_transport),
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
                    // P2-32: Never promote an empty staged eCash vault over a funded live vault
                    // when mint URLs were requested but zero mints could actually be scanned!
                    if !merged_urls.is_empty() && mints_scanned == 0 {
                        return Err(proto::ScrupleError::Transport(format!(
                            "Aborting full wallet restore: 0 of {} mint(s) could be scanned ({} failure(s)); live vault left untouched",
                            merged_urls.len(),
                            mints_failed.len()
                        )));
                    }
                    if !staged_ecash.is_sub_seed() {
                        staged_ecash
                            .apply_counter_hwms(&ecash_counter_hwm, &mint_claim_counter_hwm)
                            .await
                            .map_err(|e| {
                                proto::ScrupleError::Storage(format!(
                                    "Failed to persist staged eCash counter HWMs: {e}"
                                ))
                            })?;
                        staged_ecash
                            .mark_subseed_index_needs_confirmation()
                            .await
                            .map_err(|e| {
                                proto::ScrupleError::Storage(format!(
                                    "Failed to persist staged sub-seed confirmation flag: {e}"
                                ))
                            })?;
                    }

                    on_label("Syncing Scruple L1 coins…");
                    if let Err(e) = staged_onchain.sync().await {
                        warnings.push(format!("L1 Electrum sync warning during restore: {e}"));
                    }
                    if !staged_onchain.is_sub_seed() {
                        staged_onchain
                            .apply_index_hwms(l1_next_receive_hwm, l1_next_change_hwm)
                            .await
                            .map_err(|e| {
                                proto::ScrupleError::Storage(format!(
                                    "Failed to persist staged L1 index HWMs: {e}"
                                ))
                            })?;
                    }

                    staged_ecash.save().await.map_err(|e| {
                        proto::ScrupleError::Storage(format!(
                            "Failed to save staged eCash restore vault: {e}"
                        ))
                    })?;
                    staged_onchain.save().await.map_err(|e| {
                        proto::ScrupleError::Storage(format!(
                            "Failed to save staged L1 restore vault: {e}"
                        ))
                    })?;

                    let expected_feds = staged_ecash.state().federations.len();
                    let expected_notes = staged_ecash.state().notes.len();
                    let expected_outgoing = staged_ecash.state().outgoing_tokens.len();
                    let expected_subseed_confirm =
                        staged_ecash.state().subseed_index_needs_confirmation;
                    let expected_utxos = staged_onchain.state().utxos.len();
                    let expected_next_recv = staged_onchain.state().next_receive_index;
                    let expected_next_chg = staged_onchain.state().next_change_index;

                    let verify_ecash = open_ecash_for_compartment(
                        &compartment.seed_mode,
                        ecash_stage_key.clone(),
                        Arc::clone(&self.transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.prover),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| proto::ScrupleError::Storage(format!("Staged eCash vault verification failed: {e}")))?;

                    let verify_onchain = open_onchain_for_compartment(
                        &compartment.seed_mode,
                        onchain_stage_key.clone(),
                        Some(&electrum_url),
                        Arc::clone(&self.electrum_transport),
                        Arc::clone(&self.storage),
                        Arc::clone(&self.clock),
                    )
                    .await
                    .map_err(|e| proto::ScrupleError::Storage(format!("Staged L1 vault verification failed: {e}")))?;

                    if !verify_ecash.had_existing_vault() || !verify_onchain.had_existing_vault() {
                        return Err(proto::ScrupleError::Storage(
                            "Staged restore verification failed: one or both staged vault blobs did not persist"
                                .into(),
                        ));
                    }
                    if verify_ecash.state().federations.len() != expected_feds
                        || verify_ecash.state().notes.len() != expected_notes
                        || verify_ecash.state().outgoing_tokens.len() != expected_outgoing
                        || verify_ecash.state().subseed_index_needs_confirmation
                            != expected_subseed_confirm
                    {
                        return Err(proto::ScrupleError::Storage(
                            "Staged eCash vault round-trip verification mismatch; aborting restore promotion"
                                .into(),
                        ));
                    }
                    if verify_onchain.state().utxos.len() != expected_utxos
                        || verify_onchain.state().next_receive_index != expected_next_recv
                        || verify_onchain.state().next_change_index != expected_next_chg
                    {
                        return Err(proto::ScrupleError::Storage(
                            "Staged L1 vault round-trip verification mismatch; aborting restore promotion"
                                .into(),
                        ));
                    }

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

                let mut matches_active = false;
                if let Some(pair) = self.active.as_mut().filter(|p| {
                    p.owner_pubkey == owner_pk
                        && p.storage_namespace == compartment.keys.storage_namespace
                }) {
                    matches_active = true;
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
                    snapshot: if matches_active {
                        self.project_active()
                    } else {
                        None
                    },
                })
            }
            Req::MergeHistoricalTipActivity { records } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                if pair.ecash.is_sub_seed() {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Cannot merge Root Nostr tip activity into a SIP-0003 sub-seed compartment"
                                .into(),
                        ),
                        false,
                    ));
                }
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                    Arc::clone(&self.electrum_transport),
                    electrum_url,
                    &txid,
                    &expected_address,
                    min_amount_grains,
                    min_timestamp_secs,
                    &excluded_txids,
                    self.clock.now_secs(),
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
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
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (json, inspection) = pair
                    .onchain
                    .propose_multisig_partial_tx(&vault_id, &to_address, amount_grains, fee_rate)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::ProposedPartialTx {
                    json,
                    inspection: to_proto_partial_inspection(inspection),
                    snapshot,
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
            // ── SIP-0003 Sub-Seed Compartment RPCs ─────────────────────────
            Req::DeriveSubSeedToken { index } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let token = pair
                    .ecash
                    .derive_sub_seed_token_and_advance(index)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::SubSeedToken {
                    index,
                    token: token.as_str().to_string(),
                    snapshot,
                })
            }
            Req::AllocateNextSubSeedToken => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (index, token) = pair
                    .ecash
                    .allocate_next_sub_seed_token()
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::SubSeedToken {
                    index,
                    token: token.as_str().to_string(),
                    snapshot,
                })
            }
            Req::ConfirmNextSubseedIndex { next_index } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                pair.ecash
                    .confirm_next_subseed_index(next_index)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::Snapshot { snapshot })
            }
            Req::ExportActiveSubSeedToken => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let (index, token) = pair
                    .ecash
                    .export_active_sub_seed_token()
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::SubSeedToken {
                    index,
                    token: token.as_str().to_string(),
                    snapshot,
                })
            }
            // ── `xslms1:` Multisig QR Ceremony & Local M-of-N Vault Wizard ─
            Req::ExportCosignerKeyShareQr {
                role,
                label,
                account,
                pool_size,
            } => {
                if pool_size == 0 || pool_size > proto::MAX_MULTISIG_POOL_SIZE {
                    return Err((
                        proto::ScrupleError::InvalidArgument(format!(
                            "pool_size {pool_size} out of range 1..={}",
                            proto::MAX_MULTISIG_POOL_SIZE
                        )),
                        false,
                    ));
                }
                let pair = self.require_active().map_err(|e| (e, false))?;
                let (pk0, sk0) = pair.onchain.my_multisig_keypair(account, 0);
                let ks = create_signed_key_share(
                    pair.onchain.state().network,
                    role,
                    label,
                    pk0,
                    &sk0,
                )
                .map_err(|e| (to_proto_error(e), false))?;
                let raw = ks
                    .encode()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let frames = msqr::encode_qr_frames(&raw)
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                Ok(Resp::QrPayload { raw, frames })
            }
            Req::CreatePairingInviteQr {
                vault_name,
                threshold,
                total_keys,
                initiator_role,
                initiator_label,
                account,
                pool_size,
            } => {
                if pool_size == 0 || pool_size > proto::MAX_MULTISIG_POOL_SIZE {
                    return Err((
                        proto::ScrupleError::InvalidArgument(format!(
                            "pool_size {pool_size} out of range 1..={}",
                            proto::MAX_MULTISIG_POOL_SIZE
                        )),
                        false,
                    ));
                }
                let pair = self.require_active().map_err(|e| (e, false))?;
                let session_id = msqr::generate_session_id()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let (pk0, _) = pair.onchain.my_multisig_keypair(account, 0);
                let clean_vault = msqr::sanitize_label(&vault_name);
                let clean_init = msqr::sanitize_label(&initiator_label);
                let invite = msqr::PairingInvite {
                    network: proto_network_from_core(pair.onchain.state().network),
                    session_id,
                    threshold,
                    total_keys,
                    vault_name: if clean_vault.is_empty() {
                        format!("{threshold}-of-{total_keys} Vault")
                    } else {
                        clean_vault
                    },
                    initiator_role,
                    initiator_label: if clean_init.is_empty() {
                        initiator_role.display_name().to_string()
                    } else {
                        clean_init
                    },
                    initiator_pubkey: pk0,
                    callback_url: None,
                    account,
                    pool_size: pool_size as u16,
                };
                let raw = invite
                    .encode()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let frames = msqr::encode_qr_frames(&raw)
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let pool_size = u32::from(invite.effective_pool_size());
                let summary = proto::PairingInviteSummary {
                    network: invite.network,
                    session_id_hex: hex::encode(invite.session_id),
                    threshold: invite.threshold,
                    total_keys: invite.total_keys,
                    vault_name: invite.vault_name,
                    initiator_role: invite.initiator_role,
                    initiator_label: invite.initiator_label,
                    initiator_pubkey_hex: hex::encode(invite.initiator_pubkey),
                    account: invite.account,
                    pool_size,
                    callback_url: invite.callback_url,
                };
                Ok(Resp::PairingInviteCreated {
                    raw,
                    frames,
                    summary,
                })
            }
            Req::RespondToPairingInviteQr {
                invite_qr,
                role,
                label,
            } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let msg = msqr::MultisigQrMessage::decode(invite_qr.trim())
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let msqr::MultisigQrMessage::Invite(invite) = msg else {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Expected an xslms1:i: vault pairing invite QR".into(),
                        ),
                        false,
                    ));
                };
                let net = pair.onchain.state().network;
                if invite.network != proto_network_from_core(net) {
                    return Err((
                        proto::ScrupleError::NetworkMismatch {
                            expected: net.to_string(),
                            actual: format!("{:?}", invite.network),
                        },
                        false,
                    ));
                }
                let pool_size = u32::from(invite.effective_pool_size());
                let (pk0, sk0) = pair.onchain.my_multisig_keypair(invite.account, 0);
                if pk0 == invite.initiator_pubkey {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Cannot pair this wallet with itself — scan from a different device or sub-seed."
                                .into(),
                        ),
                        false,
                    ));
                }
                let pool = pair
                    .onchain
                    .derive_my_multisig_pubkey_pool(invite.account, pool_size)
                    .map_err(|e| (to_proto_error(e), false))?;
                let extra = pool[1..].to_vec();
                let resp = create_signed_pairing_response(
                    net,
                    invite.session_id,
                    &invite.initiator_pubkey,
                    role,
                    label,
                    pk0,
                    &sk0,
                    extra,
                )
                .map_err(|e| (to_proto_error(e), false))?;
                let raw = resp
                    .encode()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let frames = msqr::encode_qr_frames(&raw)
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let invite_summary = proto::PairingInviteSummary {
                    network: invite.network,
                    session_id_hex: hex::encode(invite.session_id),
                    threshold: invite.threshold,
                    total_keys: invite.total_keys,
                    vault_name: invite.vault_name,
                    initiator_role: invite.initiator_role,
                    initiator_label: invite.initiator_label,
                    initiator_pubkey_hex: hex::encode(invite.initiator_pubkey),
                    account: invite.account,
                    pool_size,
                    callback_url: invite.callback_url,
                };
                Ok(Resp::PairingResponseCreated {
                    raw,
                    frames,
                    invite: invite_summary,
                    local_pubkey_hex: hex::encode(pk0),
                })
            }
            Req::VerifyCosignerQr {
                qr,
                expected_session_id_hex,
                expected_initiator_pk_hex,
                expected_pool_size,
            } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let net = pair.onchain.state().network;
                let trimmed = qr.trim();
                if msqr::LanHandoffPointer::is_handoff_qr(trimmed) {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "This is a local-network LAN handoff QR (xslms1:l:). Browser wallets cannot open raw LAN TCP connections — tap 'Use Animated QR' on the cosigner device instead."
                                .into(),
                        ),
                        false,
                    ));
                }
                let msg = msqr::MultisigQrMessage::decode(trimmed)
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                match msg {
                    msqr::MultisigQrMessage::Response(resp) => {
                        let sid_hex = expected_session_id_hex.as_deref().ok_or_else(|| {
                            (
                                proto::ScrupleError::InvalidArgument(
                                    "Active pairing session_id is required to verify xslms1:r: response"
                                        .into(),
                                ),
                                false,
                            )
                        })?;
                        let expected_sid = parse_session_id_hex(sid_hex).map_err(|e| (e, false))?;
                        let init_pk = match expected_initiator_pk_hex.as_deref() {
                            Some(h) if !h.trim().is_empty() => {
                                parse_pk_hex(h, "initiator pubkey").map_err(|e| (e, false))?
                            }
                            _ => pair.onchain.my_multisig_keypair(0, 0).0,
                        };
                        if let Some(exp_ps) = expected_pool_size
                            && resp.pool_size() != exp_ps as usize
                        {
                            return Err((
                                proto::ScrupleError::InvalidArgument(format!(
                                    "Cosigner response contains {} pooled keys, expected {exp_ps}",
                                    resp.pool_size()
                                )),
                                false,
                            ));
                        }
                        let _auth =
                            verify_pairing_response_compat(&resp, net, &expected_sid, &init_pk)
                                .map_err(|e| (to_proto_error(e), false))?;
                        let full_pool: Vec<String> = resp
                            .full_pubkey_pool()
                            .into_iter()
                            .map(hex::encode)
                            .collect();
                        let pool_size = full_pool.len() as u32;
                        Ok(Resp::VerifiedCosignerQr {
                            cosigner: proto::VerifiedCosignerQr {
                                role: resp.cosigner_role,
                                label: resp.cosigner_label,
                                pubkeys_hex: full_pool,
                                backup_reserve_hex: Vec::new(),
                                pool_size,
                                from_pairing_response: true,
                            },
                        })
                    }
                    msqr::MultisigQrMessage::KeyShare(ks) => {
                        let _auth = verify_key_share_compat(&ks, net)
                            .map_err(|e| (to_proto_error(e), false))?;
                        Ok(Resp::VerifiedCosignerQr {
                            cosigner: proto::VerifiedCosignerQr {
                                role: ks.cosigner_role,
                                label: ks.cosigner_label,
                                pubkeys_hex: vec![hex::encode(ks.cosigner_pubkey)],
                                backup_reserve_hex: Vec::new(),
                                pool_size: 1,
                                from_pairing_response: false,
                            },
                        })
                    }
                    _ => Err((
                        proto::ScrupleError::InvalidArgument(
                            "Expected a cosigner pairing response (xslms1:r:) or key share (xslms1:k:)"
                                .into(),
                        ),
                        false,
                    )),
                }
            }
            Req::GenerateEphemeralBackupKey {
                account,
                pool_size,
                backup_reserve,
            } => {
                if pool_size == 0
                    || pool_size > proto::MAX_MULTISIG_POOL_SIZE
                    || backup_reserve > proto::MAX_MULTISIG_BACKUP_RESERVE
                {
                    return Err((
                        proto::ScrupleError::InvalidArgument(format!(
                            "pool_size ({pool_size}) must be in 1..={} and backup_reserve ({backup_reserve}) <= {}",
                            proto::MAX_MULTISIG_POOL_SIZE,
                            proto::MAX_MULTISIG_BACKUP_RESERVE
                        )),
                        false,
                    ));
                }
                let _ = self.require_active().map_err(|e| (e, false))?;
                let eph =
                    EphemeralBackupKey::generate_random().map_err(|e| (to_proto_error(e), false))?;
                let total_keys = (pool_size as usize).saturating_add(backup_reserve as usize);
                let all_pks = eph
                    .derive_pubkey_pool(account, 0, total_keys)
                    .map_err(|e| (to_proto_error(e), false))?;
                let pubkeys_hex: Vec<String> = all_pks[..(pool_size as usize)]
                    .iter()
                    .map(hex::encode)
                    .collect();
                let backup_reserve_hex: Vec<String> = all_pks[(pool_size as usize)..]
                    .iter()
                    .map(hex::encode)
                    .collect();
                let pubkey_hex = pubkeys_hex
                    .first()
                    .cloned()
                    .unwrap_or_else(|| hex::encode(eph.pubkey()));
                let summary = proto::EphemeralBackupKeySummary {
                    backup_id: eph.id().to_string(),
                    mnemonic_phrase: eph.mnemonic_phrase().to_string(),
                    pubkey_hex,
                    pubkeys_hex,
                    backup_reserve_hex,
                    verify_word_indices: eph.verify_word_indices(),
                };
                if self.ephemeral_backups.len() >= 4 {
                    self.ephemeral_backups.remove(0);
                }
                self.ephemeral_backups.push(eph);
                Ok(Resp::EphemeralBackupKeyCreated { summary })
            }
            Req::ClearEphemeralBackupKeys => {
                self.ephemeral_backups.clear();
                Ok(Resp::Ok)
            }
            Req::CreateMultisigVault {
                name,
                threshold,
                account,
                pool_size,
                session_id_hex,
                cosigners,
                ephemeral_backup_ids,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                if pool_size == 0 || pool_size > proto::MAX_MULTISIG_POOL_SIZE {
                    return Err((
                        proto::ScrupleError::InvalidArgument(format!(
                            "pool_size {pool_size} out of range 1..={}",
                            proto::MAX_MULTISIG_POOL_SIZE
                        )),
                        false,
                    ));
                }
                let mut parsed_cosigners = Vec::with_capacity(cosigners.len());
                let mut used_local_self = false;
                for c in cosigners {
                    let pool = if c.pubkeys_hex.is_empty() {
                        if used_local_self {
                            return Err((
                                proto::ScrupleError::InvalidArgument(
                                    "Cannot include this device as cosigner more than once".into(),
                                ),
                                false,
                            ));
                        }
                        used_local_self = true;
                        let pair = self.require_active().map_err(|e| (e, false))?;
                        pair.onchain
                            .derive_my_multisig_pubkey_pool(account, pool_size)
                            .map_err(|e| (to_proto_error(e), false))?
                    } else {
                        let mut p = Vec::with_capacity(c.pubkeys_hex.len());
                        for h in &c.pubkeys_hex {
                            p.push(parse_pk_hex(h, "cosigner pubkey").map_err(|e| (e, false))?);
                        }
                        p
                    };
                    if pool.len() != pool_size as usize {
                        return Err((
                            proto::ScrupleError::InvalidArgument(format!(
                                "Cosigner {:?} has {} keys, expected pool_size {pool_size}",
                                c.label,
                                pool.len()
                            )),
                            false,
                        ));
                    }
                    let reserve = if c.backup_reserve_hex.is_empty() {
                        None
                    } else {
                        let mut res = Vec::with_capacity(c.backup_reserve_hex.len());
                        for h in &c.backup_reserve_hex {
                            res.push(
                                parse_pk_hex(h, "backup reserve pubkey")
                                    .map_err(|e| (e, false))?,
                            );
                        }
                        Some(res)
                    };
                    parsed_cosigners.push((
                        c.label,
                        onchain_role_from_proto(c.role),
                        pool,
                        reserve,
                    ));
                }
                let now = self.clock.now_secs();
                let vault = MultisigVault::new_with_pools(
                    name,
                    threshold,
                    account,
                    parsed_cosigners,
                    now,
                )
                .map_err(|e| (to_proto_error(e), false))?;

                let session_id = match session_id_hex.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(h) => parse_session_id_hex(h).map_err(|e| (e, false))?,
                    None => msqr::generate_session_id().map_err(|e| {
                        (proto::ScrupleError::InvalidArgument(e.to_string()), false)
                    })?,
                };

                let (vault_id, security_code, compact_qr_raw, compact_qr_frames, backup_json) = {
                    let pair = self.require_active_mut().map_err(|e| (e, false))?;
                    let saved = pair
                        .onchain
                        .upsert_multisig_vault(vault)
                        .await
                        .map_err(|e| (to_proto_error(e), false))?;
                    let net = pair.onchain.state().network;
                    let security_code = saved
                        .security_code(net)
                        .map_err(|e| (to_proto_error(e), false))?;
                    let compact_payload =
                        final_payload_from_multisig_vault(&saved, net, session_id, true)
                            .map_err(|e| (to_proto_error(e), false))?;
                    let compact_qr_raw = compact_payload.encode().map_err(|e| {
                        (proto::ScrupleError::InvalidArgument(e.to_string()), false)
                    })?;
                    let compact_qr_frames = msqr::encode_qr_frames(&compact_qr_raw).map_err(
                        |e| (proto::ScrupleError::InvalidArgument(e.to_string()), false),
                    )?;
                    let backup_json = pair
                        .onchain
                        .export_multisig_vault_backup(&saved.id)
                        .map_err(|e| (to_proto_error(e), false))?;
                    (
                        saved.id,
                        security_code,
                        compact_qr_raw,
                        compact_qr_frames,
                        backup_json,
                    )
                };
                if !ephemeral_backup_ids.is_empty() {
                    self.ephemeral_backups
                        .retain(|b| !ephemeral_backup_ids.iter().any(|id| id == b.id()));
                }
                let snapshot = self.project_active().expect("active");
                Ok(Resp::FinalVaultCreated {
                    vault_id,
                    security_code,
                    compact_qr_raw,
                    compact_qr_frames,
                    backup_json,
                    snapshot,
                })
            }
            Req::ExportFinalVaultQr { vault_id, compact } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let vault = pair.onchain.get_multisig_vault(&vault_id).ok_or_else(|| {
                    (
                        proto::ScrupleError::InvalidArgument(format!(
                            "multisig vault {vault_id} not found"
                        )),
                        false,
                    )
                })?;
                let session_id = msqr::generate_session_id()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let payload = final_payload_from_multisig_vault(
                    vault,
                    pair.onchain.state().network,
                    session_id,
                    compact,
                )
                .map_err(|e| (to_proto_error(e), false))?;
                let raw = payload
                    .encode()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let frames = msqr::encode_qr_frames(&raw)
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                Ok(Resp::QrPayload { raw, frames })
            }
            Req::PreviewFinalVaultQr { qr } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let net = pair.onchain.state().network;
                let msg = msqr::MultisigQrMessage::decode(qr.trim())
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let msqr::MultisigQrMessage::FinalVault(payload) = msg else {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Expected an xslms1:v: final multisig vault QR".into(),
                        ),
                        false,
                    ));
                };
                if payload.network != proto_network_from_core(net) {
                    return Err((
                        proto::ScrupleError::NetworkMismatch {
                            expected: net.to_string(),
                            actual: format!("{:?}", payload.network),
                        },
                        false,
                    ));
                }
                validate_final_vault_pubkeys(&payload).map_err(|e| (to_proto_error(e), false))?;
                let (my_pk0, _) = pair.onchain.my_multisig_keypair(payload.account, 0);
                let is_local_cosigner = payload.cosigners.iter().any(|c| c.pubkey == my_pk0);
                let bech32m_address = payload
                    .bech32m_address()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let security_code = payload
                    .security_code()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                Ok(Resp::FinalVaultQrPreview {
                    preview: proto::FinalVaultQrPreview {
                        vault_name: payload.vault_name.clone(),
                        threshold: payload.threshold,
                        total_cosigners: payload.cosigners.len(),
                        pool_size: payload.pool_size(),
                        account: payload.account,
                        bech32m_address,
                        security_code,
                        cosigner_labels: payload
                            .cosigners
                            .iter()
                            .map(|c| c.label.clone())
                            .collect(),
                        is_local_cosigner,
                    },
                })
            }
            Req::ImportFinalVaultQr { qr } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let msg = msqr::MultisigQrMessage::decode(qr.trim())
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let msqr::MultisigQrMessage::FinalVault(payload) = msg else {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Expected an xslms1:v: final multisig vault QR".into(),
                        ),
                        false,
                    ));
                };
                let now = self.clock.now_secs();
                let vault_id = {
                    let pair = self.require_active_mut().map_err(|e| (e, false))?;
                    let vault = multisig_vault_from_final_payload(
                        &payload,
                        pair.onchain.state().network,
                        now,
                    )
                    .map_err(|e| (to_proto_error(e), false))?;
                    let saved = pair
                        .onchain
                        .upsert_multisig_vault(vault)
                        .await
                        .map_err(|e| (to_proto_error(e), false))?;
                    saved.id
                };
                let snapshot = self.project_active().expect("active");
                Ok(Resp::StringWithSnapshot {
                    value: vault_id,
                    snapshot,
                })
            }
            Req::EncodePartialTxQr { partial_tx_json } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let ptx =
                    PartialTx::from_json(&partial_tx_json).map_err(|e| (to_proto_error(e), false))?;
                let wire = cosign_request_from_partial_tx(pair.onchain.state().network, &ptx)
                    .map_err(|e| (to_proto_error(e), false))?;
                let raw = wire
                    .encode()
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let frames = msqr::encode_qr_frames(&raw)
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                Ok(Resp::QrPayload { raw, frames })
            }
            Req::DecodePartialTxQr { qr } => {
                let pair = self.require_active().map_err(|e| (e, false))?;
                let msg = msqr::MultisigQrMessage::decode(qr.trim())
                    .map_err(|e| (proto::ScrupleError::InvalidArgument(e.to_string()), false))?;
                let msqr::MultisigQrMessage::CosignRequest(payload) = msg else {
                    return Err((
                        proto::ScrupleError::InvalidArgument(
                            "Expected an xslms1:p: multisig cosign request QR".into(),
                        ),
                        false,
                    ));
                };
                let net = pair.onchain.state().network;
                let ptx = partial_tx_from_cosign_request(&payload, net)
                    .map_err(|e| (to_proto_error(e), false))?;
                let trusted = pair.onchain.trusted_multisig_addr_hashes();
                let inspection = ptx
                    .inspect(net, &trusted)
                    .map_err(|e| (to_proto_error(e), false))?;
                let partial_tx_json =
                    ptx.to_json_pretty().map_err(|e| (to_proto_error(e), false))?;
                Ok(Resp::DecodedPartialTxQr {
                    partial_tx_json,
                    inspection: to_proto_partial_inspection(inspection),
                })
            }
            // ── Outgoing HTLC Creation & Invoice Management RPCs ───────────
            Req::CreateHtlcInvoice {
                fed_id_hex,
                amount_grains,
                hash_alg,
                memo,
            } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let fed_id = match fed_id_hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(h) => Some(parse_hash32_hex(h, "federation ID").map_err(|e| (e, false))?),
                    None => None,
                };
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let (inv, preimage) = pair
                    .ecash
                    .htlc_create_invoice_with_alg(fed_id.as_ref(), amount_grains, hash_alg, &memo)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let created = proto::CreatedHtlcInvoice {
                    htlc_digest_hex: inv.htlc_digest_hex,
                    preimage_hex: hex::encode(*preimage),
                    receiver_pk_hex: inv.receiver_pk_hex,
                    hash_alg,
                    amount_grains,
                    memo: memo.trim().to_string(),
                };
                let snapshot = self.project_active().expect("active");
                Ok(Resp::HtlcInvoiceCreated {
                    invoice: created,
                    snapshot,
                })
            }
            Req::CreateHtlcNote {
                fed_id_hex,
                default_federation_id,
                amount_grains,
                receiver_pk_hex,
                htlc_digest_hex,
                hash_alg,
                locktime_offset_secs,
                memo,
            } => {
                if locktime_offset_secs < proto::MIN_HTLC_LOCKTIME_MARGIN_SECS {
                    return Err((
                        proto::ScrupleError::Htlc(format!(
                            "HTLC locktime offset must be at least {} seconds (5 minutes)",
                            proto::MIN_HTLC_LOCKTIME_MARGIN_SECS
                        )),
                        false,
                    ));
                }
                if locktime_offset_secs > proto::MAX_HTLC_LOCKTIME_OFFSET_SECS {
                    return Err((
                        proto::ScrupleError::Htlc(format!(
                            "HTLC locktime offset exceeds maximum {} seconds (30 days)",
                            proto::MAX_HTLC_LOCKTIME_OFFSET_SECS
                        )),
                        false,
                    ));
                }
                let receiver_pk =
                    parse_pk_hex(&receiver_pk_hex, "recipient SQIsign public key")
                        .map_err(|e| (e, false))?;
                let htlc_digest =
                    parse_hash32_hex(&htlc_digest_hex, "HTLC payment hash digest")
                        .map_err(|e| (e, false))?;

                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let fed_id = Self::resolve_target_fed(
                    &pair.ecash,
                    fed_id_hex.as_deref(),
                    default_federation_id.as_deref(),
                )
                .map_err(|e| (e, false))?;
                let (res, abs_locktime) = match hash_alg {
                    proto::HtlcHashAlgorithm::Blake3 => {
                        let (r, lock) = pair
                            .ecash
                            .htlc_create_note(
                                &fed_id,
                                amount_grains,
                                htlc_digest,
                                receiver_pk,
                                locktime_offset_secs,
                                &memo,
                            )
                            .await
                            .map_err(|e| (to_proto_error(e), true))?;
                        (r, lock.locktime)
                    }
                    proto::HtlcHashAlgorithm::Sha256 => {
                        let (r, lock) = pair
                            .ecash
                            .htlc_create_sha256_note(
                                &fed_id,
                                amount_grains,
                                htlc_digest,
                                receiver_pk,
                                locktime_offset_secs,
                                &memo,
                            )
                            .await
                            .map_err(|e| (to_proto_error(e), true))?;
                        (r, lock.locktime)
                    }
                };
                let created = proto::CreatedHtlcNote {
                    token: res.token,
                    amount_grains: res.amount_grains,
                    fee_grains: res.fee_grains,
                    htlc_digest_hex: hex::encode(htlc_digest),
                    hash_alg,
                    locktime: abs_locktime,
                    outgoing_id: res.outgoing_id,
                };
                let snapshot = self.project_active().expect("active");
                Ok(Resp::HtlcNoteCreated {
                    result: created,
                    snapshot,
                })
            }
            Req::DeleteHtlcInvoice { htlc_digest_hex } => {
                self.ensure_fresh().await.map_err(|e| (e, false))?;
                let pair = self.require_active_mut().map_err(|e| (e, false))?;
                let removed = pair
                    .ecash
                    .delete_htlc_invoice(&htlc_digest_hex)
                    .await
                    .map_err(|e| (to_proto_error(e), false))?;
                let snapshot = self.project_active().expect("active");
                Ok(Resp::BoolWithSnapshot {
                    value: removed,
                    snapshot,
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
                Some((info, cached_urls)) => {
                    let policy = GatewayUrlPolicy::strict_mainnet(allow_onion);
                    let urls: Vec<String> = cached_urls
                        .into_iter()
                        .filter(|u| validate_untrusted_gateway_url(u, policy).is_ok())
                        .collect();
                    let min_required = if info.custody.guardians_total > 1 {
                        usize::from(
                            info.custody
                                .guardians_total
                                .saturating_sub(info.custody.threshold)
                                .saturating_add(1),
                        )
                        .max(1)
                    } else {
                        1
                    };
                    if urls.len() < min_required {
                        failed_keys.push(fed_hex);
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
                    let discovered = resolve_canonical_guardian_urls(&info, allow_onion);
                    let mut dns_verified = Vec::with_capacity(discovered.len());
                    for u in discovered {
                        if self.transport.verify_untrusted_gateway_dns(&u).await.is_ok() {
                            dns_verified.push(u);
                        }
                    }
                    let urls_to_use = if info.custody.guardians_total > 1 {
                        let min_required = usize::from(
                            info.custody
                                .guardians_total
                                .saturating_sub(info.custody.threshold)
                                .saturating_add(1),
                        )
                        .max(1);
                        if dns_verified.len() < min_required {
                            failed_keys.push(fed_hex);
                            continue;
                        }
                        dns_verified
                    } else if dns_verified.is_empty() {
                        vec![canon]
                    } else {
                        dns_verified
                    };
                    if self.observer.fed_cache.len() >= MAX_OBSERVER_FEDS
                        && !self.observer.fed_cache.contains_key(&fed_hex)
                        && let Some(evict) = self.observer.fed_order.pop_front()
                    {
                        self.observer.fed_cache.remove(&evict);
                    }
                    self.observer
                        .fed_cache
                        .insert(fed_hex.clone(), (info.clone(), urls_to_use.clone()));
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

#[allow(clippy::too_many_arguments)]
async fn verify_l1_stateless<T: ScrupleTransport>(
    transport: Arc<T>,
    electrum_url: String,
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
    min_timestamp_secs: Option<i64>,
    excluded_txids: &[String],
    now_secs: u64,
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
        // P2-31: Enforce timestamp validity and replay protection directly against the
        // BLAKE3-verified `header.timestamp`, failing closed if missing/zero, rejecting
        // wildly future timestamps (> now + MAX_FUTURE_BLOCK_TIME), and cross-checking
        // unauthenticated `vtx.timestamp` when present.
        if header.timestamp == 0 {
            return Err(proto::ScrupleError::InvalidResponse(format!(
                "SPV block header at height {bh} has missing/zero timestamp"
            )));
        }
        if now_secs > 0
            && header.timestamp
                > now_secs.saturating_add(crate::onchain::state::MAX_FUTURE_BLOCK_TIME)
        {
            return Err(proto::ScrupleError::InvalidResponse(format!(
                "SPV block header timestamp {} at height {bh} exceeds local clock + {}s",
                header.timestamp,
                crate::onchain::state::MAX_FUTURE_BLOCK_TIME
            )));
        }
        let hdr_ts = i64::try_from(header.timestamp).map_err(|_| {
            proto::ScrupleError::InvalidResponse(format!(
                "SPV block header timestamp {} overflowed i64 at height {bh}",
                header.timestamp
            ))
        })?;
        if let Some(ts) = tx_ts
            && ts != hdr_ts
        {
            return Err(proto::ScrupleError::InvalidResponse(format!(
                "Electrum tx timestamp ({ts}) disagrees with BLAKE3-verified block header timestamp ({hdr_ts}) at height {bh}"
            )));
        }
        if let Some(min_ts) = min_timestamp_secs
            && min_ts > 0
            && hdr_ts < min_ts.saturating_sub(600)
        {
            return Err(proto::ScrupleError::InvalidArgument(format!(
                "Transaction {actual_txid} confirmed in block predating order creation timestamp (replay rejected)"
            )));
        }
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
    let inferred_ns =
        proto::infer_storage_namespace_from_live_key(owner_pubkey, ecash.storage_key())
            .ok()
            .flatten();
    project_snapshot_with_namespace(owner_pubkey, ecash, onchain, inferred_ns)
}

/// Project both active Scruple engines with an explicit `storage_namespace` into a UI snapshot.
pub fn project_snapshot_with_namespace<T, S, P, C>(
    owner_pubkey: &str,
    ecash: &ScrupleEcashEngine<T, S, P, C>,
    onchain: &mut ScrupleOnChainEngine<T, S, C>,
    storage_namespace: Option<String>,
) -> proto::ScrupleProjectedSnapshot
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{
    let is_imported = storage_namespace
        .as_deref()
        .is_some_and(|ns| ns.starts_with("imp_"));
    project_snapshot_with_compartment(owner_pubkey, ecash, onchain, storage_namespace, is_imported)
}

/// Project both active Scruple engines with explicit compartment metadata into a UI snapshot.
pub fn project_snapshot_with_compartment<T, S, P, C>(
    owner_pubkey: &str,
    ecash: &ScrupleEcashEngine<T, S, P, C>,
    onchain: &mut ScrupleOnChainEngine<T, S, C>,
    storage_namespace: Option<String>,
    is_imported_subseed: bool,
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
        .map(|t| {
            let (htlc_hash_alg, locktime, htlc_digest_hex) = if t.has_lock_descriptor {
                decode_token_offline(&t.token)
                    .ok()
                    .and_then(|d| d.notes.into_iter().next())
                    .map(|n| match n.lock {
                        DecodedLock::Htlc {
                            htlc_digest_hex,
                            locktime,
                            ..
                        } => (
                            Some(proto::HtlcHashAlgorithm::Blake3),
                            Some(locktime),
                            Some(htlc_digest_hex),
                        ),
                        DecodedLock::HtlcSha256 {
                            htlc_digest_hex,
                            locktime,
                            ..
                        } => (
                            Some(proto::HtlcHashAlgorithm::Sha256),
                            Some(locktime),
                            Some(htlc_digest_hex),
                        ),
                        DecodedLock::P2pk { locktime, .. } => {
                            (None, (locktime > 0).then_some(locktime), None)
                        }
                        DecodedLock::Bearer => (None, None, None),
                    })
                    .unwrap_or((None, None, None))
            } else {
                (None, None, None)
            };
            proto::OutgoingTokenSnapshot {
                id: t.id.clone(),
                fed_id: hex::encode(t.fed_id),
                amount_grains: t.amount_grains,
                fee_grains: t.fee_grains,
                memo: t.memo.clone(),
                created_at: t.created_at,
                status: to_proto_outgoing_status(t.status),
                has_lock_descriptor: t.has_lock_descriptor,
                htlc_hash_alg,
                locktime,
                htlc_digest_hex,
            }
        })
        .collect();

    let mut htlc_invoices: Vec<proto::HtlcInvoiceSummary> = ecash
        .state()
        .htlc_secrets
        .values()
        .map(|r| proto::HtlcInvoiceSummary {
            htlc_digest_hex: r.htlc_digest_hex.clone(),
            fed_id: r.fed_id_hex.clone(),
            amount_grains: r.amount_grains,
            hash_alg: r.hash_alg,
            memo: r.memo.clone(),
            created_at: r.created_at,
            claimed: false,
        })
        .collect();
    htlc_invoices.sort_by_key(|a| std::cmp::Reverse(a.created_at));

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
        storage_namespace,
        is_imported_subseed,
        next_subseed_index: ecash.state().next_subseed_index,
        subseed_index_needs_confirmation: ecash.state().subseed_index_needs_confirmation,
        htlc_invoices,
    }
}

fn parse_pk_hex(raw: &str, label: &str) -> Result<[u8; PK_LEN], proto::ScrupleError> {
    let trimmed = raw.trim();
    let bytes = hex::decode(trimmed).map_err(|_| {
        proto::ScrupleError::InvalidArgument(format!("Invalid hex for {label}"))
    })?;
    bytes.try_into().map_err(|_| {
        proto::ScrupleError::InvalidArgument(format!(
            "{label} must be {PK_LEN} bytes ({} hex chars)",
            PK_LEN * 2
        ))
    })
}

fn parse_session_id_hex(raw: &str) -> Result<[u8; 8], proto::ScrupleError> {
    let trimmed = raw.trim();
    let bytes = hex::decode(trimmed).map_err(|_| {
        proto::ScrupleError::InvalidArgument("Invalid hex for pairing session_id".into())
    })?;
    let arr: [u8; 8] = bytes.try_into().map_err(|_| {
        proto::ScrupleError::InvalidArgument(
            "pairing session_id must be 8 bytes (16 hex chars)".into(),
        )
    })?;
    if arr == [0u8; 8] {
        return Err(proto::ScrupleError::InvalidArgument(
            "pairing session_id must be non-zero".into(),
        ));
    }
    Ok(arr)
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use scruple_cash_core::{
        CompactNote, HtlcLock, HtlcSha256Lock, LockDescriptor, P2pkLock, TokenV1,
        SUITE_PQ_STARK_BLAKE3, TOKEN_VERSION_V1,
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
        let htlc_sha256 = LockDescriptor::HtlcSha256(HtlcSha256Lock {
            htlc_digest: [0x88u8; 32],
            receiver_pk: [0x42u8; PK_LEN],
            locktime: 1_900_000_000,
            refund_pk: [0x24u8; PK_LEN],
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
                CompactNote {
                    tree_id: 1,
                    leaf_index: 4,
                    amount: 4000,
                    secret: [0xa4; 32],
                    lock_desc: Some(htlc_sha256.to_bytes()),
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
                proto::CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 4,
                    amount: 4000,
                    secret: [0xa4; 32],
                    lock_desc: Some(htlc_sha256.to_bytes()),
                },
            ],
        )
        .unwrap();
        assert_eq!(tok, re_encoded);
    }

    #[tokio::test]
    async fn observer_batch_dns_validates_discovered_guardians_and_fails_closed() {
        use crate::ecash::engine::tests::{
            build_valid_bucket0_subtree_and_root, make_test_3of4_with_keys, DummyProver,
            FixedClock, MemStorage,
        };
        use crate::traits::{HttpResponse, TransportError};
        use std::sync::Mutex;

        let (info, sks) = make_test_3of4_with_keys(10);
        let fed_hex = hex::encode(info.federation_id);
        let cm = [0x66u8; 32];
        let cm_hex = hex::encode(cm);
        let (root, sub) =
            build_valid_bucket0_subtree_and_root(&info, &sks, 1, 15, 1_750_000_100, &[(4, cm)]);

        struct ObserverDnsTransport {
            info: FederationInfo,
            root: MerkleRootResponse,
            sub: MerkleSubtreeResponse,
            allowed_prefixes: Mutex<Vec<String>>,
            fetched_urls: Mutex<Vec<String>>,
        }
        #[async_trait::async_trait(?Send)]
        impl ScrupleTransport for ObserverDnsTransport {
            async fn get(&self, url: &str) -> Result<HttpResponse, TransportError> {
                self.fetched_urls.lock().unwrap().push(url.to_string());
                if url.ends_with("/v1/info") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.info).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/root/1") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.root).unwrap(),
                    });
                }
                if url.contains("/v1/merkle/subtree/1/0") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&self.sub).unwrap(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn post_json(
                &self,
                _url: &str,
                _body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                Ok(HttpResponse {
                    status: 404,
                    body: Vec::new(),
                })
            }
            async fn verify_untrusted_gateway_dns(&self, url: &str) -> Result<(), String> {
                let allowed = self.allowed_prefixes.lock().unwrap();
                if allowed.iter().any(|p| url.starts_with(p)) {
                    Ok(())
                } else {
                    Err(format!("DNS SSRF rejected {url}"))
                }
            }
        }

        // Case 1: Only g0 passes DNS on a 3-of-4 federation (< f+1 = 2) -> must fail closed!
        let transport = Arc::new(ObserverDnsTransport {
            info: info.clone(),
            root,
            sub,
            allowed_prefixes: Mutex::new(vec!["https://g0.mint.example".to_string()]),
            fetched_urls: Mutex::new(Vec::new()),
        });
        let mut host = ScrupleEngineHost::new(
            Arc::clone(&transport),
            Arc::new(MemStorage::default()),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_100)),
        );
        let item = proto::ObserverTipVerifyItem {
            fed_id_hex: fed_hex.clone(),
            gateway_url: "https://g0.mint.example".to_string(),
            tree_id: 1,
            leaf_index: 4,
            cm_hex: cm_hex.clone(),
        };
        let (verified, failed) = host
            .verify_observer_batch(vec![item.clone()], false, None, &BTreeMap::new())
            .await;
        assert!(verified.is_empty());
        assert!(failed.contains(&fed_hex));
        assert!(
            transport
                .fetched_urls
                .lock()
                .unwrap()
                .iter()
                .all(|u| u.starts_with("https://g0.mint.example")),
            "DNS-rejected guardians must never be contacted"
        );

        // Case 2: g0 + g1 pass DNS (>= f+1 = 2) while g2/g3 fail -> verifies cleanly without contacting g2/g3.
        transport
            .allowed_prefixes
            .lock()
            .unwrap()
            .push("https://g1.mint.example".to_string());
        transport.fetched_urls.lock().unwrap().clear();
        let (verified2, failed2) = host
            .verify_observer_batch(vec![item], false, None, &BTreeMap::new())
            .await;
        assert_eq!(verified2, vec![cm_hex]);
        assert!(failed2.is_empty());
        assert!(
            transport
                .fetched_urls
                .lock()
                .unwrap()
                .iter()
                .all(|u| u.starts_with("https://g0.mint.example")
                    || u.starts_with("https://g1.mint.example")),
            "DNS-rejected g2/g3 must never be contacted"
        );
    }

    #[tokio::test]
    async fn h4_worker_init_and_restore_isolate_root_derived_and_imported_compartments() {
        use crate::ecash::derive_sip0003_sub_seed_token;
        use crate::ecash::engine::tests::{DummyProver, FixedClock};
        use crate::traits::{HttpResponse, TransportError};
        use scruple_cash_core::{mnemonic_to_master_seed, parse_mnemonic_24};
        use std::sync::Mutex;

        const MNEMONIC_A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        const MNEMONIC_B: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";

        struct OfflineTransport;
        #[async_trait::async_trait(?Send)]
        impl ScrupleTransport for OfflineTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline test".into()))
            }
            async fn post_json(
                &self,
                _url: &str,
                _body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline test".into()))
            }
        }

        #[derive(Default)]
        struct TrackingStorage {
            blobs: Mutex<BTreeMap<String, Vec<u8>>>,
            promoted: Mutex<Vec<(String, String, String, String)>>,
        }
        #[async_trait::async_trait(?Send)]
        impl ScrupleStorage for TrackingStorage {
            async fn load_blob(&self, key: &str) -> crate::error::ScrupleResult<Option<Vec<u8>>> {
                Ok(self.blobs.lock().unwrap().get(key).cloned())
            }
            async fn save_blob(&self, key: &str, data: &[u8]) -> crate::error::ScrupleResult<()> {
                self.blobs
                    .lock()
                    .unwrap()
                    .insert(key.to_string(), data.to_vec());
                Ok(())
            }
            async fn delete_blob(&self, key: &str) -> crate::error::ScrupleResult<()> {
                self.blobs.lock().unwrap().remove(key);
                Ok(())
            }
            async fn promote_staged_vault_blobs(
                &self,
                owner_pubkey: &str,
                ecash_live_key: &str,
                ecash_stage_key: &str,
                onchain_live_key: &str,
                onchain_stage_key: &str,
            ) -> crate::error::ScrupleResult<()> {
                self.promoted.lock().unwrap().push((
                    ecash_live_key.to_string(),
                    ecash_stage_key.to_string(),
                    onchain_live_key.to_string(),
                    onchain_stage_key.to_string(),
                ));
                let ecash_bytes = self
                    .load_blob(ecash_stage_key)
                    .await?
                    .ok_or_else(|| ScrupleError::Storage("missing ecash stage".into()))?;
                let onchain_bytes = self
                    .load_blob(onchain_stage_key)
                    .await?
                    .ok_or_else(|| ScrupleError::Storage("missing onchain stage".into()))?;
                self.save_blob(ecash_live_key, &ecash_bytes).await?;
                self.save_blob(onchain_live_key, &onchain_bytes).await?;
                self.cleanup_staged_restore_blobs(owner_pubkey, ecash_stage_key, onchain_stage_key)
                    .await;
                Ok(())
            }
        }

        let owner_pk = "ab".repeat(32);
        let seed_b = mnemonic_to_master_seed(&parse_mnemonic_24(MNEMONIC_B).unwrap(), "");
        // Imported token ALSO has subseed_index = 1, from a different master seed B!
        let imported_tok1 = derive_sip0003_sub_seed_token(&seed_b, 1).unwrap();

        let storage = Arc::new(TrackingStorage::default());
        let mut host = ScrupleEngineHost::new(
            Arc::new(OfflineTransport),
            Arc::clone(&storage),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_750_000_000)),
        );

        let make_init = |mnemonic: &str,
                         subseed_index: Option<u32>,
                         subseed_token: Option<String>,
                         storage_namespace: Option<String>| {
            proto::ScrupleWorkerRequest::Init {
                owner_pubkey: owner_pk.clone(),
                mnemonic: mnemonic.to_string(),
                electrum_url: "https://electrum.scruple.money".to_string(),
                default_cors_proxy_url: None,
                cors_proxies: BTreeMap::new(),
                soft_balance_cap_grains: None,
                default_mint_dismissed: true,
                allow_onion_http: false,
                ecash_counter_hwm: BTreeMap::new(),
                mint_claim_counter_hwm: BTreeMap::new(),
                l1_next_receive_hwm: 20,
                l1_next_change_hwm: 21,
                legacy_unsent_tips: Vec::new(),
                skip_mint_quote_ids: Vec::new(),
                subseed_index,
                subseed_token,
                storage_namespace,
            }
        };

        // 1. Strict validation failures before opening any engine:
        for bad_req in [
            // storage_namespace on root compartment
            make_init(MNEMONIC_A, None, None, Some("sub1".into())),
            // invalid namespace chars / suffix collision
            make_init(MNEMONIC_A, Some(1), None, Some("_bak".into())),
            make_init(MNEMONIC_A, Some(1), None, Some("sub1__rev".into())),
            make_init(MNEMONIC_A, Some(1), None, Some("../evil".into())),
            make_init(MNEMONIC_A, Some(1), None, Some(String::new())),
            // slot 0
            make_init(MNEMONIC_A, Some(0), None, Some("sub0".into())),
            // both subseed_index and subseed_token
            make_init(
                MNEMONIC_A,
                Some(1),
                Some(imported_tok1.to_string()),
                Some("imp_abc".into()),
            ),
            // leading/trailing whitespace in subseed_token (SIP-0003 §3.4 strict!)
            make_init(
                "",
                None,
                Some(format!(" {}", imported_tok1.as_str())),
                Some("imp_abc".into()),
            ),
        ] {
            assert!(
                matches!(
                    host.dispatch(bad_req, |_| {}).await,
                    proto::ScrupleWorkerOutcome::Err { .. }
                ),
                "invalid compartment Init request must be rejected"
            );
        }

        // 2. Init Root (None): applies L1 HWMs (20, 21).
        let proto::ScrupleWorkerOutcome::Ok {
            response: proto::ScrupleWorkerResponse::InitResult { snapshot: root_snap, .. },
        } = host
            .dispatch(make_init(MNEMONIC_A, None, None, None), |_| {})
            .await
        else {
            panic!("root Init failed");
        };
        assert_eq!(root_snap.subseed_index, None);
        assert_eq!(root_snap.storage_namespace, None);
        assert_eq!(root_snap.l1_next_receive_hwm, 20);
        assert_eq!(root_snap.l1_next_change_hwm, 21);

        // 3. Init Derived slot 1 (Some("sub1")): isolated eCash AND L1 keys, ignores root L1 HWMs!
        let proto::ScrupleWorkerOutcome::Ok {
            response: proto::ScrupleWorkerResponse::InitResult { snapshot: sub1_snap, .. },
        } = host
            .dispatch(
                make_init(MNEMONIC_A, Some(1), None, Some("sub1".into())),
                |_| {},
            )
            .await
        else {
            panic!("sub1 Init failed");
        };
        assert_eq!(sub1_snap.subseed_index, Some(1));
        assert_eq!(sub1_snap.storage_namespace.as_deref(), Some("sub1"));
        assert_eq!(sub1_snap.l1_next_receive_hwm, 0);
        assert_eq!(sub1_snap.l1_next_change_hwm, 1);

        // 4. Init Imported slot 1 (Some("imp_abc")) with EMPTY root mnemonic:
        //    proves BOTH eCash & L1 derive strictly from the token and never fall back to mnemonic!
        let proto::ScrupleWorkerOutcome::Ok {
            response: proto::ScrupleWorkerResponse::InitResult { snapshot: imp_snap, .. },
        } = host
            .dispatch(
                make_init(
                    "",
                    None,
                    Some(imported_tok1.to_string()),
                    Some("imp_abc".into()),
                ),
                |_| {},
            )
            .await
        else {
            panic!("imp_abc Init failed");
        };
        assert_eq!(imp_snap.subseed_index, Some(1));
        assert_eq!(imp_snap.storage_namespace.as_deref(), Some("imp_abc"));
        assert_eq!(imp_snap.l1_next_receive_hwm, 0);
        assert_eq!(imp_snap.l1_next_change_hwm, 1);

        // All 3 compartments MUST have completely disjoint eCash lock keys, L1 addresses, and multisig keys!
        assert_ne!(root_snap.tip_sqisign_pk, sub1_snap.tip_sqisign_pk);
        assert_ne!(root_snap.tip_sqisign_pk, imp_snap.tip_sqisign_pk);
        assert_ne!(sub1_snap.tip_sqisign_pk, imp_snap.tip_sqisign_pk);
        assert_ne!(root_snap.current_l1_address, sub1_snap.current_l1_address);
        assert_ne!(root_snap.current_l1_address, imp_snap.current_l1_address);
        assert_ne!(sub1_snap.current_l1_address, imp_snap.current_l1_address);
        assert_ne!(
            root_snap.my_multisig_pubkey_hex,
            sub1_snap.my_multisig_pubkey_hex
        );
        assert_ne!(
            sub1_snap.my_multisig_pubkey_hex,
            imp_snap.my_multisig_pubkey_hex
        );

        // 5. FullWalletRestore across None, Some("sub1"), and Some("imp_abc"):
        //    stages to namespace-scoped keys and promotes strictly into each compartment's own live keys.
        let make_restore = |mnemonic: &str,
                            subseed_index: Option<u32>,
                            subseed_token: Option<String>,
                            storage_namespace: Option<String>| {
            proto::ScrupleWorkerRequest::FullWalletRestore {
                owner_pubkey: owner_pk.clone(),
                mnemonic: mnemonic.to_string(),
                validated_urls: Vec::new(),
                electrum_url: "https://electrum.scruple.money".to_string(),
                default_cors_proxy_url: None,
                cors_proxies: BTreeMap::new(),
                soft_balance_cap_grains: None,
                allow_onion_http: false,
                ecash_counter_hwm: BTreeMap::new(),
                mint_claim_counter_hwm: BTreeMap::new(),
                l1_next_receive_hwm: 20,
                l1_next_change_hwm: 21,
                subseed_index,
                subseed_token,
                storage_namespace,
            }
        };

        for (mnemonic, idx, tok, ns, expected_pk) in [
            (MNEMONIC_A, None, None, None, root_snap.tip_sqisign_pk.clone()),
            (
                MNEMONIC_A,
                Some(1),
                None,
                Some("sub1".into()),
                sub1_snap.tip_sqisign_pk.clone(),
            ),
            (
                "",
                None,
                Some(imported_tok1.to_string()),
                Some("imp_abc".into()),
                imp_snap.tip_sqisign_pk.clone(),
            ),
        ] {
            let proto::ScrupleWorkerOutcome::Ok {
                response:
                    proto::ScrupleWorkerResponse::FullRestoreResult {
                        owned_sqisign_pks, ..
                    },
            } = host
                .dispatch(make_restore(mnemonic, idx, tok, ns), |_| {})
                .await
            else {
                panic!("FullWalletRestore failed");
            };
            assert!(
                owned_sqisign_pks.contains(&expected_pk),
                "FullWalletRestore must verify and return the exact compartment's SQIsign key"
            );
        }

        let promotions = storage.promoted.lock().unwrap().clone();
        assert_eq!(promotions.len(), 3);
        assert_eq!(
            promotions[0],
            (
                format!("scruple_ecash_{owner_pk}"),
                format!("scruple_ecash_restore_stage_{owner_pk}"),
                format!("scruple_onchain_{owner_pk}"),
                format!("scruple_onchain_restore_stage_{owner_pk}"),
            )
        );
        assert_eq!(
            promotions[1],
            (
                format!("scruple_ecash_{owner_pk}_sub1"),
                format!("scruple_ecash_restore_stage_{owner_pk}_sub1"),
                format!("scruple_onchain_{owner_pk}_sub1"),
                format!("scruple_onchain_restore_stage_{owner_pk}_sub1"),
            )
        );
        assert_eq!(
            promotions[2],
            (
                format!("scruple_ecash_{owner_pk}_imp_abc"),
                format!("scruple_ecash_restore_stage_{owner_pk}_imp_abc"),
                format!("scruple_onchain_{owner_pk}_imp_abc"),
                format!("scruple_onchain_restore_stage_{owner_pk}_imp_abc"),
            )
        );

        // Verify both derived sub1 AND imported imp_abc vaults coexist without AEAD collision!
        let blobs = storage.blobs.lock().unwrap();
        assert!(blobs.contains_key(&format!("scruple_ecash_{owner_pk}")));
        assert!(blobs.contains_key(&format!("scruple_onchain_{owner_pk}")));
        assert!(blobs.contains_key(&format!("scruple_ecash_{owner_pk}_sub1")));
        assert!(blobs.contains_key(&format!("scruple_onchain_{owner_pk}_sub1")));
        assert!(blobs.contains_key(&format!("scruple_ecash_{owner_pk}_imp_abc")));
        assert!(blobs.contains_key(&format!("scruple_onchain_{owner_pk}_imp_abc")));
        // Every blob key matches the account prefix purge predicate.
        for key in blobs.keys() {
            assert!(
                proto::matches_scruple_account_blob_key(key, &owner_pk),
                "stored key {key} must be matched by account prefix purge"
            );
        }
    }

    #[tokio::test]
    async fn h4_subseed_restore_crash_recovery_never_overwrites_primary_root_vault() {
        use crate::ecash::engine::tests::{DummyProver, FixedClock};
        use crate::traits::{HttpResponse, TransportError};
        use std::sync::Mutex;

        const MNEMONIC_A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

        struct OfflineTransport;
        #[async_trait::async_trait(?Send)]
        impl ScrupleTransport for OfflineTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline".into()))
            }
            async fn post_json(&self, _url: &str, _b: &str) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline".into()))
            }
        }

        /// Mirrors `PlatformScrupleStorage`'s JSON commit-marker crash recovery protocol.
        #[derive(Default)]
        struct CrashRecoveryStorage {
            blobs: Mutex<BTreeMap<String, Vec<u8>>>,
            markers: Mutex<BTreeMap<String, serde_json::Value>>,
        }
        #[async_trait::async_trait(?Send)]
        impl ScrupleStorage for CrashRecoveryStorage {
            async fn load_blob(&self, key: &str) -> crate::error::ScrupleResult<Option<Vec<u8>>> {
                Ok(self.blobs.lock().unwrap().get(key).cloned())
            }
            async fn save_blob(&self, key: &str, data: &[u8]) -> crate::error::ScrupleResult<()> {
                self.blobs
                    .lock()
                    .unwrap()
                    .insert(key.to_string(), data.to_vec());
                Ok(())
            }
            async fn delete_blob(&self, key: &str) -> crate::error::ScrupleResult<()> {
                self.blobs.lock().unwrap().remove(key);
                Ok(())
            }
            async fn promote_staged_vault_blobs(
                &self,
                owner_pubkey: &str,
                ecash_live_key: &str,
                ecash_stage_key: &str,
                onchain_live_key: &str,
                onchain_stage_key: &str,
            ) -> crate::error::ScrupleResult<()> {
                let ns = proto::infer_storage_namespace_from_live_key(owner_pubkey, ecash_live_key)
                    .map_err(|e| ScrupleError::Storage(e.to_string()))?;
                let expected = proto::scruple_vault_keys(owner_pubkey, ns.as_deref())
                    .map_err(|e| ScrupleError::Storage(e.to_string()))?;
                if ecash_live_key != expected.ecash_key
                    || ecash_stage_key != expected.ecash_stage_key
                    || onchain_live_key != expected.l1_key
                    || onchain_stage_key != expected.l1_stage_key
                {
                    return Err(ScrupleError::Storage("namespace mismatch".into()));
                }
                let eb = self
                    .load_blob(ecash_stage_key)
                    .await?
                    .ok_or_else(|| ScrupleError::Storage("missing ecash stage".into()))?;
                let lb = self
                    .load_blob(onchain_stage_key)
                    .await?
                    .ok_or_else(|| ScrupleError::Storage("missing l1 stage".into()))?;
                let marker_key =
                    proto::scruple_restore_commit_marker_key(owner_pubkey, ns.as_deref())
                        .map_err(|e| ScrupleError::Storage(e.to_string()))?;
                let marker = proto::ScrupleRestoreCommitMarker {
                    storage_namespace: expected.storage_namespace,
                    ecash_key: expected.ecash_key,
                    l1_key: expected.l1_key,
                    ecash_stage_key: Some(expected.ecash_stage_key),
                    l1_stage_key: Some(expected.l1_stage_key),
                };
                self.markers
                    .lock()
                    .unwrap()
                    .insert(marker_key, serde_json::to_value(marker).unwrap());
                self.save_blob(ecash_live_key, &eb).await?;
                self.save_blob(onchain_live_key, &lb).await?;
                self.cleanup_staged_restore_blobs(owner_pubkey, ecash_stage_key, onchain_stage_key)
                    .await;
                Ok(())
            }
            async fn cleanup_staged_restore_blobs(
                &self,
                owner_pubkey: &str,
                ecash_stage_key: &str,
                onchain_stage_key: &str,
            ) {
                let _ = self.delete_blob(ecash_stage_key).await;
                let _ = self.delete_blob(onchain_stage_key).await;
                if let Ok(ns) =
                    proto::infer_storage_namespace_from_stage_key(owner_pubkey, ecash_stage_key)
                    && let Ok(mk) =
                        proto::scruple_restore_commit_marker_key(owner_pubkey, ns.as_deref())
                {
                    self.markers.lock().unwrap().remove(&mk);
                }
            }
            async fn reconcile_orphaned_restore_staging(&self, owner_pubkey: &str) {
                let pk = owner_pubkey.trim().to_ascii_lowercase();
                let mut candidates: BTreeSet<Option<String>> = BTreeSet::new();
                candidates.insert(None);
                for key in self.blobs.lock().unwrap().keys() {
                    if let Ok(ns) = proto::infer_storage_namespace_from_stage_key(&pk, key) {
                        candidates.insert(ns);
                    }
                }
                for ns in candidates {
                    let Ok(keys) = proto::scruple_vault_keys(&pk, ns.as_deref()) else {
                        continue;
                    };
                    let Ok(mk) = proto::scruple_restore_commit_marker_key(&pk, ns.as_deref()) else {
                        continue;
                    };
                    let raw = self.markers.lock().unwrap().get(&mk).cloned();
                    match raw {
                        Some(serde_json::Value::Object(map)) => {
                            if let Ok(marker) = serde_json::from_value::<
                                proto::ScrupleRestoreCommitMarker,
                            >(serde_json::Value::Object(map))
                                && let Ok(verified) = proto::validate_restore_commit_marker(
                                    &pk,
                                    ns.as_deref(),
                                    &marker,
                                )
                            {
                                let _ = self
                                    .promote_staged_vault_blobs(
                                        &pk,
                                        &verified.ecash_key,
                                        &verified.ecash_stage_key,
                                        &verified.l1_key,
                                        &verified.l1_stage_key,
                                    )
                                    .await;
                            } else {
                                self.cleanup_staged_restore_blobs(
                                    &pk,
                                    &keys.ecash_stage_key,
                                    &keys.l1_stage_key,
                                )
                                .await;
                            }
                        }
                        _ => {
                            self.cleanup_staged_restore_blobs(
                                &pk,
                                &keys.ecash_stage_key,
                                &keys.l1_stage_key,
                            )
                            .await;
                        }
                    }
                }
            }
        }

        let owner_pk = "cd".repeat(32);
        let root_keys = proto::scruple_vault_keys(&owner_pk, None).unwrap();
        let sub1_keys = proto::scruple_vault_keys(&owner_pk, Some("sub1")).unwrap();
        let imp_keys = proto::scruple_vault_keys(&owner_pk, Some("imp_abc")).unwrap();

        let storage = Arc::new(CrashRecoveryStorage::default());
        let transport = Arc::new(OfflineTransport);
        let prover = Arc::new(DummyProver);
        let clock = Arc::new(FixedClock(1_750_000_000));

        // Seed primary root vault blobs with real encrypted state!
        let root_ecash = ScrupleEcashEngine::open_from_mnemonic(
            MNEMONIC_A,
            Network::Mainnet,
            root_keys.ecash_key.clone(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&prover),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        root_ecash.save().await.unwrap();
        let root_onchain = ScrupleOnChainEngine::open_from_mnemonic(
            MNEMONIC_A,
            Network::Mainnet,
            root_keys.l1_key.clone(),
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        root_onchain.save().await.unwrap();
        let root_ecash_before = storage.load_blob(&root_keys.ecash_key).await.unwrap().unwrap();
        let root_l1_before = storage.load_blob(&root_keys.l1_key).await.unwrap().unwrap();

        // Case 1: Committed crash mid-promotion for `sub1` -> promotes ONLY `sub1`, NEVER touches root!
        let sub1_stage_ecash = ScrupleEcashEngine::open_from_mnemonic_with_subseed(
            MNEMONIC_A,
            Some(1),
            Network::Mainnet,
            sub1_keys.ecash_stage_key.clone(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&prover),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        sub1_stage_ecash.save().await.unwrap();
        let sub1_stage_l1 = ScrupleOnChainEngine::open_from_mnemonic_with_subseed(
            MNEMONIC_A,
            Some(1),
            Network::Mainnet,
            sub1_keys.l1_stage_key.clone(),
            None,
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        sub1_stage_l1.save().await.unwrap();
        let sub1_mk = proto::scruple_restore_commit_marker_key(&owner_pk, Some("sub1")).unwrap();
        storage.markers.lock().unwrap().insert(
            sub1_mk.clone(),
            serde_json::to_value(proto::ScrupleRestoreCommitMarker {
                storage_namespace: Some("sub1".into()),
                ecash_key: sub1_keys.ecash_key.clone(),
                l1_key: sub1_keys.l1_key.clone(),
                ecash_stage_key: Some(sub1_keys.ecash_stage_key.clone()),
                l1_stage_key: Some(sub1_keys.l1_stage_key.clone()),
            })
            .unwrap(),
        );

        // Case 2: Uncommitted crash during `imp_abc` restore (no commit marker) -> cleans staging only!
        storage
            .save_blob(&imp_keys.ecash_stage_key, b"uncommitted-imp-ecash")
            .await
            .unwrap();
        storage
            .save_blob(&imp_keys.l1_stage_key, b"uncommitted-imp-l1")
            .await
            .unwrap();

        storage.reconcile_orphaned_restore_staging(&owner_pk).await;

        // Primary root vault MUST be 100% byte-for-byte untouched!
        assert_eq!(
            storage.load_blob(&root_keys.ecash_key).await.unwrap().unwrap(),
            root_ecash_before
        );
        assert_eq!(
            storage.load_blob(&root_keys.l1_key).await.unwrap().unwrap(),
            root_l1_before
        );
        // `sub1` WAS promoted cleanly and decrypts as slot 1; its staging + marker are gone.
        let recovered_sub1_ecash = ScrupleEcashEngine::open_from_mnemonic_with_subseed(
            MNEMONIC_A,
            Some(1),
            Network::Mainnet,
            sub1_keys.ecash_key.clone(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&prover),
            Arc::clone(&clock),
        )
        .await
        .unwrap();
        assert!(recovered_sub1_ecash.had_existing_vault());
        assert_eq!(recovered_sub1_ecash.subseed_index(), Some(1));
        assert!(storage.load_blob(&sub1_keys.ecash_stage_key).await.unwrap().is_none());
        assert!(storage.load_blob(&sub1_keys.l1_stage_key).await.unwrap().is_none());
        assert!(!storage.markers.lock().unwrap().contains_key(&sub1_mk));

        // Uncommitted `imp_abc` staging was deleted without creating live blobs.
        assert!(storage.load_blob(&imp_keys.ecash_stage_key).await.unwrap().is_none());
        assert!(storage.load_blob(&imp_keys.ecash_key).await.unwrap().is_none());

        // Case 3: Tampered commit marker pointing sub1 staging at root live keys MUST be refused!
        storage
            .save_blob(&sub1_keys.ecash_stage_key, b"tampered-stage-ecash")
            .await
            .unwrap();
        storage
            .save_blob(&sub1_keys.l1_stage_key, b"tampered-stage-l1")
            .await
            .unwrap();
        storage.markers.lock().unwrap().insert(
            sub1_mk.clone(),
            serde_json::to_value(proto::ScrupleRestoreCommitMarker {
                storage_namespace: Some("sub1".into()),
                ecash_key: root_keys.ecash_key.clone(),
                l1_key: root_keys.l1_key.clone(),
                ecash_stage_key: Some(sub1_keys.ecash_stage_key.clone()),
                l1_stage_key: Some(sub1_keys.l1_stage_key.clone()),
            })
            .unwrap(),
        );
        storage.reconcile_orphaned_restore_staging(&owner_pk).await;
        assert_eq!(
            storage.load_blob(&root_keys.ecash_key).await.unwrap().unwrap(),
            root_ecash_before,
            "tampered sub-seed commit marker must NEVER overwrite primary root vault"
        );
        assert_eq!(
            storage.load_blob(&root_keys.l1_key).await.unwrap().unwrap(),
            root_l1_before
        );
        assert!(storage.load_blob(&sub1_keys.ecash_stage_key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn wave4_sip0003_multisig_qr_and_htlc_worker_rpcs_end_to_end() {
        use crate::ecash::engine::tests::{DummyProver, FixedClock, MemStorage};
        use crate::traits::{HttpResponse, TransportError};
        use async_trait::async_trait;
        use std::sync::Mutex;

        struct OfflineTransport;
        #[async_trait(?Send)]
        impl ScrupleTransport for OfflineTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline".into()))
            }
            async fn post_json(
                &self,
                _url: &str,
                _body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline".into()))
            }
        }

        const MNEMONIC_A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        const MNEMONIC_B: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow legal winner thank year wave sausage worth useful legal winner thank yellow";

        let storage_a = Arc::new(MemStorage(Mutex::new(BTreeMap::new())));
        let mut host_a = ScrupleEngineHost::new(
            Arc::new(OfflineTransport),
            Arc::clone(&storage_a),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_700_000_000)),
        );
        let storage_b = Arc::new(MemStorage(Mutex::new(BTreeMap::new())));
        let mut host_b = ScrupleEngineHost::new(
            Arc::new(OfflineTransport),
            Arc::clone(&storage_b),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_700_000_000)),
        );

        let init_req = |owner: &str, mnem: &str, sub_idx: Option<u32>, sub_tok: Option<String>, ns: Option<String>| {
            proto::ScrupleWorkerRequest::Init {
                owner_pubkey: owner.into(),
                mnemonic: mnem.into(),
                electrum_url: "https://electrum.scruple.money".into(),
                default_cors_proxy_url: None,
                cors_proxies: BTreeMap::new(),
                default_mint_dismissed: true,
                soft_balance_cap_grains: None,
                allow_onion_http: false,
                ecash_counter_hwm: BTreeMap::new(),
                mint_claim_counter_hwm: BTreeMap::new(),
                l1_next_receive_hwm: 0,
                l1_next_change_hwm: 0,
                legacy_unsent_tips: Vec::new(),
                skip_mint_quote_ids: Vec::new(),
                subseed_index: sub_idx,
                subseed_token: sub_tok,
                storage_namespace: ns,
            }
        };

        // 1. Init Root wallet A and exercise SIP-0003 RPCs
        let owner_a = "11".repeat(32);
        let _ = host_a
            .dispatch(init_req(&owner_a, MNEMONIC_A, None, None, None), |_| {})
            .await;

        // Root refuses ExportActiveSubSeedToken
        assert!(matches!(
            host_a
                .dispatch(proto::ScrupleWorkerRequest::ExportActiveSubSeedToken, |_| {})
                .await,
            proto::ScrupleWorkerOutcome::Err { .. }
        ));

        // AllocateNextSubSeedToken produces slot #1 and advances next_subseed_index -> 2
        let (slot1_token, snap1) = match host_a
            .dispatch(proto::ScrupleWorkerRequest::AllocateNextSubSeedToken, |_| {})
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::SubSeedToken { index, token, snapshot },
            } => {
                assert_eq!(index, 1);
                (token, snapshot)
            }
            other => panic!("expected SubSeedToken, got {other:?}"),
        };
        assert_eq!(snap1.next_subseed_index, 2);

        // ConfirmNextSubseedIndex raises floor to 5
        let snap_confirmed = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::ConfirmNextSubseedIndex { next_index: 5 },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::Snapshot { snapshot },
            } => snapshot,
            other => panic!("expected Snapshot, got {other:?}"),
        };
        assert_eq!(snap_confirmed.next_subseed_index, 5);
        assert!(!snap_confirmed.subseed_index_needs_confirmation);

        // Open imported sub-seed compartment on host_b, verify ExportActiveSubSeedToken matches & nested derive is refused
        let owner_b = "22".repeat(32);
        let imp_ns = format!(
            "imp_{}",
            proto::inspect_sub_seed_token_offline(&slot1_token)
                .unwrap()
                .compartment_id_hex
        );
        let imp_snap = match host_b
            .dispatch(
                init_req(&owner_b, "", None, Some(slot1_token.clone()), Some(imp_ns)),
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::InitResult { snapshot, .. },
            } => snapshot,
            other => panic!("expected InitResult for imported sub-seed, got {other:?}"),
        };
        assert!(imp_snap.is_imported_subseed);
        assert_eq!(imp_snap.subseed_index, Some(1));

        match host_b
            .dispatch(proto::ScrupleWorkerRequest::ExportActiveSubSeedToken, |_| {})
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::SubSeedToken { index, token, .. },
            } => {
                assert_eq!(index, 1);
                assert_eq!(token, slot1_token);
            }
            other => panic!("expected ExportActiveSubSeedToken success, got {other:?}"),
        }
        assert!(matches!(
            host_b
                .dispatch(proto::ScrupleWorkerRequest::DeriveSubSeedToken { index: 2 }, |_| {})
                .await,
            proto::ScrupleWorkerOutcome::Err { .. }
        ));

        // 2. Full 2-of-3 local multisig QR ceremony (Device A + Device B + Paper Backup)
        let _ = host_b
            .dispatch(init_req(&owner_b, MNEMONIC_B, None, None, None), |_| {})
            .await;

        let (invite_raw, invite_summary) = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::CreatePairingInviteQr {
                    vault_name: "Wave4 Vault".into(),
                    threshold: 2,
                    total_keys: 3,
                    initiator_role: proto::CosignerRole::Desktop,
                    initiator_label: "Desktop A".into(),
                    account: 0,
                    pool_size: 2,
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response:
                    proto::ScrupleWorkerResponse::PairingInviteCreated { raw, summary, .. },
            } => (raw, summary),
            other => panic!("expected PairingInviteCreated, got {other:?}"),
        };

        let resp_raw = match host_b
            .dispatch(
                proto::ScrupleWorkerRequest::RespondToPairingInviteQr {
                    invite_qr: invite_raw,
                    role: proto::CosignerRole::Phone,
                    label: "Phone B".into(),
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::PairingResponseCreated { raw, .. },
            } => raw,
            other => panic!("expected PairingResponseCreated, got {other:?}"),
        };

        let verified_b = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::VerifyCosignerQr {
                    qr: resp_raw,
                    expected_session_id_hex: Some(invite_summary.session_id_hex.clone()),
                    expected_initiator_pk_hex: Some(invite_summary.initiator_pubkey_hex.clone()),
                    expected_pool_size: Some(2),
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::VerifiedCosignerQr { cosigner },
            } => cosigner,
            other => panic!("expected VerifiedCosignerQr, got {other:?}"),
        };
        assert_eq!(verified_b.pubkeys_hex.len(), 2);

        let eph = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::GenerateEphemeralBackupKey {
                    account: 0,
                    pool_size: 2,
                    backup_reserve: 2,
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::EphemeralBackupKeyCreated { summary },
            } => summary,
            other => panic!("expected EphemeralBackupKeyCreated, got {other:?}"),
        };
        assert_eq!(eph.pubkeys_hex.len(), 2);
        assert_eq!(eph.backup_reserve_hex.len(), 2);

        // Derive Host A's own 2-key pool for inclusion in CreateMultisigVault.
        let host_a_pool: Vec<String> = host_a
            .active
            .as_ref()
            .unwrap()
            .onchain
            .derive_my_multisig_pubkey_pool(0, 2)
            .unwrap()
            .into_iter()
            .map(hex::encode)
            .collect();

        let (vault_id_a, sec_code_a, compact_qr) = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::CreateMultisigVault {
                    name: "Wave4 Vault".into(),
                    threshold: 2,
                    account: 0,
                    pool_size: 2,
                    session_id_hex: Some(invite_summary.session_id_hex),
                    cosigners: vec![
                        proto::CreateVaultCosignerInput {
                            role: proto::CosignerRole::Desktop,
                            label: "Desktop A".into(),
                            pubkeys_hex: host_a_pool,
                            backup_reserve_hex: Vec::new(),
                        },
                        proto::CreateVaultCosignerInput {
                            role: verified_b.role,
                            label: verified_b.label,
                            pubkeys_hex: verified_b.pubkeys_hex,
                            backup_reserve_hex: Vec::new(),
                        },
                        proto::CreateVaultCosignerInput {
                            role: proto::CosignerRole::OfflineBackup,
                            label: "Paper Backup".into(),
                            pubkeys_hex: eph.pubkeys_hex,
                            backup_reserve_hex: eph.backup_reserve_hex,
                        },
                    ],
                    ephemeral_backup_ids: vec![eph.backup_id],
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response:
                    proto::ScrupleWorkerResponse::FinalVaultCreated {
                        vault_id,
                        security_code,
                        compact_qr_raw,
                        ..
                    },
            } => (vault_id, security_code, compact_qr_raw),
            other => panic!("expected FinalVaultCreated, got {other:?}"),
        };
        assert!(host_a.ephemeral_backups.is_empty());

        // Host B previews & imports compact `xslms1:v:` and matches identical security code & vault ID!
        let preview_b = match host_b
            .dispatch(
                proto::ScrupleWorkerRequest::PreviewFinalVaultQr {
                    qr: compact_qr.clone(),
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::FinalVaultQrPreview { preview },
            } => preview,
            other => panic!("expected FinalVaultQrPreview, got {other:?}"),
        };
        assert_eq!(preview_b.security_code, sec_code_a);
        assert!(preview_b.is_local_cosigner);

        let vault_id_b = match host_b
            .dispatch(
                proto::ScrupleWorkerRequest::ImportFinalVaultQr { qr: compact_qr },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::StringWithSnapshot { value, .. },
            } => value,
            other => panic!("expected ImportFinalVaultQr success, got {other:?}"),
        };
        assert_eq!(vault_id_a, vault_id_b);

        // 3. HTLC invoice creation returns preimage once; snapshot NEVER exposes preimage!
        let (created_inv, inv_snap) = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::CreateHtlcInvoice {
                    fed_id_hex: None,
                    amount_grains: 50_000,
                    hash_alg: proto::HtlcHashAlgorithm::Sha256,
                    memo: "atomic swap".into(),
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::HtlcInvoiceCreated { invoice, snapshot },
            } => (invoice, snapshot),
            other => panic!("expected HtlcInvoiceCreated, got {other:?}"),
        };
        assert_eq!(created_inv.preimage_hex.len(), 64);
        assert_eq!(inv_snap.htlc_invoices.len(), 1);
        let snap_json = serde_json::to_string(&inv_snap).unwrap();
        assert!(
            !snap_json.contains(&created_inv.preimage_hex),
            "Projected snapshot MUST NEVER contain HTLC preimage secret!"
        );

        // Locktime offset below 300s safety floor is hard-rejected.
        assert!(matches!(
            host_a
                .dispatch(
                    proto::ScrupleWorkerRequest::CreateHtlcNote {
                        fed_id_hex: None,
                        default_federation_id: None,
                        amount_grains: 5_000,
                        receiver_pk_hex: created_inv.receiver_pk_hex,
                        htlc_digest_hex: created_inv.htlc_digest_hex.clone(),
                        hash_alg: proto::HtlcHashAlgorithm::Blake3,
                        locktime_offset_secs: 60,
                        memo: "too short".into(),
                    },
                    |_| {},
                )
                .await,
            proto::ScrupleWorkerOutcome::Err { .. }
        ));

        // DeleteHtlcInvoice cleans up secret record.
        let deleted = match host_a
            .dispatch(
                proto::ScrupleWorkerRequest::DeleteHtlcInvoice {
                    htlc_digest_hex: created_inv.htlc_digest_hex,
                },
                |_| {},
            )
            .await
        {
            proto::ScrupleWorkerOutcome::Ok {
                response: proto::ScrupleWorkerResponse::BoolWithSnapshot { value, snapshot },
            } => {
                assert!(snapshot.htlc_invoices.is_empty());
                value
            }
            other => panic!("expected BoolWithSnapshot, got {other:?}"),
        };
        assert!(deleted);
    }

    #[tokio::test]
    async fn p0_11_p1_27_p2_32_ensure_fresh_mutators_subseed_tip_guard_and_staged_restore_abort() {
        use crate::ecash::engine::tests::{DummyProver, FixedClock};
        use crate::traits::{HttpResponse, TransportError};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Mutex;

        const MNEMONIC_A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

        struct OfflineTransport;
        #[async_trait::async_trait(?Send)]
        impl ScrupleTransport for OfflineTransport {
            async fn get(&self, _url: &str) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline".into()))
            }
            async fn post_json(
                &self,
                _url: &str,
                _body_json: &str,
            ) -> Result<HttpResponse, TransportError> {
                Err(TransportError::Network("offline".into()))
            }
        }

        #[derive(Default)]
        struct FaultStorage {
            blobs: Mutex<BTreeMap<String, Vec<u8>>>,
            external_bump: AtomicBool,
            reload_checks: AtomicUsize,
            fail_staged_save: AtomicBool,
            promoted_count: AtomicUsize,
            cleaned_count: AtomicUsize,
        }

        #[async_trait::async_trait(?Send)]
        impl ScrupleStorage for FaultStorage {
            async fn load_blob(&self, key: &str) -> crate::error::ScrupleResult<Option<Vec<u8>>> {
                Ok(self.blobs.lock().unwrap().get(key).cloned())
            }
            async fn save_blob(&self, key: &str, data: &[u8]) -> crate::error::ScrupleResult<()> {
                if self.fail_staged_save.load(Ordering::SeqCst)
                    && key.contains("_restore_stage_")
                {
                    return Err(ScrupleError::Storage("simulated quota exceeded on staged save".into()));
                }
                self.blobs
                    .lock()
                    .unwrap()
                    .insert(key.to_string(), data.to_vec());
                Ok(())
            }
            async fn delete_blob(&self, key: &str) -> crate::error::ScrupleResult<()> {
                self.blobs.lock().unwrap().remove(key);
                Ok(())
            }
            async fn has_external_revision_bump(&self, _owner_pubkey: &str) -> bool {
                self.reload_checks.fetch_add(1, Ordering::SeqCst);
                self.external_bump.swap(false, Ordering::SeqCst)
            }
            async fn promote_staged_vault_blobs(
                &self,
                _owner_pubkey: &str,
                _ecash_live_key: &str,
                _ecash_stage_key: &str,
                _onchain_live_key: &str,
                _onchain_stage_key: &str,
            ) -> crate::error::ScrupleResult<()> {
                self.promoted_count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            async fn cleanup_staged_restore_blobs(
                &self,
                _owner_pubkey: &str,
                ecash_stage_key: &str,
                onchain_stage_key: &str,
            ) {
                self.cleaned_count.fetch_add(1, Ordering::SeqCst);
                let _ = self.delete_blob(ecash_stage_key).await;
                let _ = self.delete_blob(onchain_stage_key).await;
            }
        }

        let owner_pk = "cd".repeat(32);
        let storage = Arc::new(FaultStorage::default());
        let mut host = ScrupleEngineHost::new(
            Arc::new(OfflineTransport),
            Arc::clone(&storage),
            Arc::new(DummyProver),
            Arc::new(FixedClock(1_800_000_000)),
        );

        // Initialize Root compartment so live vault blobs exist.
        let init_out = host
            .dispatch(
                proto::ScrupleWorkerRequest::Init {
                    owner_pubkey: owner_pk.clone(),
                    mnemonic: MNEMONIC_A.to_string(),
                    electrum_url: "https://electrum.scruple.money".to_string(),
                    default_cors_proxy_url: None,
                    cors_proxies: BTreeMap::new(),
                    soft_balance_cap_grains: None,
                    default_mint_dismissed: true,
                    allow_onion_http: false,
                    ecash_counter_hwm: BTreeMap::new(),
                    mint_claim_counter_hwm: BTreeMap::new(),
                    l1_next_receive_hwm: 0,
                    l1_next_change_hwm: 1,
                    legacy_unsent_tips: Vec::new(),
                    skip_mint_quote_ids: Vec::new(),
                    subseed_index: None,
                    subseed_token: None,
                    storage_namespace: None,
                },
                |_| {},
            )
            .await;
        assert!(matches!(init_out, proto::ScrupleWorkerOutcome::Ok { .. }));

        // 1. P0-11: Verify EVERY mutating handler runs `ensure_fresh()` (`has_external_revision_bump`).
        let mutator_reqs = vec![
            proto::ScrupleWorkerRequest::ApplyPrefs {
                allow_onion_http: false,
                default_cors_proxy_url: None,
                ecash_counter_hwm: BTreeMap::new(),
                mint_claim_counter_hwm: BTreeMap::new(),
                l1_next_receive_hwm: 0,
                l1_next_change_hwm: 1,
            },
            proto::ScrupleWorkerRequest::RecoverPending {
                skip_mint_quote_ids: Vec::new(),
                active_watch_quote_ids: None,
            },
            proto::ScrupleWorkerRequest::SyncOnchain,
            proto::ScrupleWorkerRequest::SyncIncremental {
                changed_addr_hashes: None,
                include_pending_mints: false,
                skip_mint_quote_ids: Vec::new(),
                active_watch_quote_ids: None,
            },
            proto::ScrupleWorkerRequest::MergeHistoricalTipActivity { records: Vec::new() },
            proto::ScrupleWorkerRequest::RecordActivityDedup {
                record: proto::EcashTxRecord {
                    id: "dedup_1".into(),
                    kind: proto::EcashTxKind::Receive,
                    fed_id_hex: "00".repeat(32),
                    amount_grains: 1_000,
                    fee_grains: 1,
                    timestamp: 1_800_000_000,
                    memo: String::new(),
                    reference: None,
                    counterparty_pubkey: None,
                },
            },
            proto::ScrupleWorkerRequest::UpsertStoredUnsentTip {
                record: proto::StoredUnsentTipRecord {
                    id: "unsent_1".into(),
                    recipient_pubkey: "ee".repeat(32),
                    fed_id: "00".repeat(32),
                    amount_grains: 1_000,
                    comment: String::new(),
                    token: "scashA_dummy".into(),
                    salt_hex: None,
                    gateway_url: None,
                    locktime: 0,
                    anonymous: false,
                    created_at: 1_800_000_000,
                    last_error: String::new(),
                    target_event_id: None,
                    target_coordinate: None,
                    target_kind: None,
                },
            },
            proto::ScrupleWorkerRequest::RemoveStoredUnsentTip {
                id: "unsent_1".into(),
            },
        ];
        for req in mutator_reqs {
            let before = storage.reload_checks.load(Ordering::SeqCst);
            let _ = host.dispatch(req, |_| {}).await;
            assert!(
                storage.reload_checks.load(Ordering::SeqCst) > before,
                "mutating handler must invoke ensure_fresh()"
            );
        }

        // 2. P2-32a: `FullWalletRestore` with non-empty `validated_urls` when `mints_scanned == 0`
        //    MUST abort promotion and run cleanup, leaving live vault untouched.
        let zero_mints_out = host
            .dispatch(
                proto::ScrupleWorkerRequest::FullWalletRestore {
                    owner_pubkey: owner_pk.clone(),
                    mnemonic: MNEMONIC_A.to_string(),
                    validated_urls: vec!["https://unreachable.mint.example".to_string()],
                    electrum_url: "https://electrum.scruple.money".to_string(),
                    default_cors_proxy_url: None,
                    cors_proxies: BTreeMap::new(),
                    soft_balance_cap_grains: None,
                    allow_onion_http: false,
                    ecash_counter_hwm: BTreeMap::new(),
                    mint_claim_counter_hwm: BTreeMap::new(),
                    l1_next_receive_hwm: 0,
                    l1_next_change_hwm: 1,
                    subseed_index: None,
                    subseed_token: None,
                    storage_namespace: None,
                },
                |_| {},
            )
            .await;
        assert!(
            matches!(zero_mints_out, proto::ScrupleWorkerOutcome::Err { .. }),
            "mints_scanned == 0 with non-empty mint URLs must abort restore"
        );
        assert_eq!(storage.promoted_count.load(Ordering::SeqCst), 0);
        assert!(storage.cleaned_count.load(Ordering::SeqCst) >= 1);

        // 3. P2-32b: `FullWalletRestore` when staged `save()` fails MUST propagate error,
        //    clean up staged blobs, and NEVER promote over live vault.
        storage.fail_staged_save.store(true, Ordering::SeqCst);
        let save_fail_out = host
            .dispatch(
                proto::ScrupleWorkerRequest::FullWalletRestore {
                    owner_pubkey: owner_pk.clone(),
                    mnemonic: MNEMONIC_A.to_string(),
                    validated_urls: Vec::new(),
                    electrum_url: "https://electrum.scruple.money".to_string(),
                    default_cors_proxy_url: None,
                    cors_proxies: BTreeMap::new(),
                    soft_balance_cap_grains: None,
                    allow_onion_http: false,
                    ecash_counter_hwm: BTreeMap::new(),
                    mint_claim_counter_hwm: BTreeMap::new(),
                    l1_next_receive_hwm: 5,
                    l1_next_change_hwm: 5,
                    subseed_index: None,
                    subseed_token: None,
                    storage_namespace: None,
                },
                |_| {},
            )
            .await;
        assert!(
            matches!(save_fail_out, proto::ScrupleWorkerOutcome::Err { .. }),
            "staged vault save failure must abort FullWalletRestore"
        );
        assert_eq!(storage.promoted_count.load(Ordering::SeqCst), 0);
        storage.fail_staged_save.store(false, Ordering::SeqCst);

        // 4. P1-27: `MergeHistoricalTipActivity` on an active SIP-0003 sub-seed MUST be rejected.
        let sub_init = host
            .dispatch(
                proto::ScrupleWorkerRequest::Init {
                    owner_pubkey: owner_pk.clone(),
                    mnemonic: MNEMONIC_A.to_string(),
                    electrum_url: "https://electrum.scruple.money".to_string(),
                    default_cors_proxy_url: None,
                    cors_proxies: BTreeMap::new(),
                    soft_balance_cap_grains: None,
                    default_mint_dismissed: true,
                    allow_onion_http: false,
                    ecash_counter_hwm: BTreeMap::new(),
                    mint_claim_counter_hwm: BTreeMap::new(),
                    l1_next_receive_hwm: 0,
                    l1_next_change_hwm: 1,
                    legacy_unsent_tips: Vec::new(),
                    skip_mint_quote_ids: Vec::new(),
                    subseed_index: Some(1),
                    subseed_token: None,
                    storage_namespace: Some("sub1".into()),
                },
                |_| {},
            )
            .await;
        assert!(matches!(sub_init, proto::ScrupleWorkerOutcome::Ok { .. }));
        let merge_sub = host
            .dispatch(
                proto::ScrupleWorkerRequest::MergeHistoricalTipActivity { records: Vec::new() },
                |_| {},
            )
            .await;
        assert!(
            matches!(merge_sub, proto::ScrupleWorkerOutcome::Err { .. }),
            "MergeHistoricalTipActivity must be rejected on SIP-0003 sub-seed compartments"
        );
    }
}
