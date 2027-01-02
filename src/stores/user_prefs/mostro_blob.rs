//! [`MostroPrefsBlob`] — unified Mostro preferences encrypted to self via
//! the Mostro identity key (sync NIP-44).

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::stores::mostro::creation_ledger::CreationLedgerEntry;
use crate::stores::mostro::node_config::MostroNodeConfig;
use crate::stores::mostro::notification_store::MostroNotification;
use crate::stores::mostro::trade_store::{
    StatusTransitionOptions, Trade, TradeRole, TradeStatus,
};
use crate::stores::ui::p2p_settings::MostroSettings;
use crate::stores::user_prefs::apply::BlobSource;
use crate::stores::user_prefs::encrypt;
use crate::stores::user_prefs::save::{Queue, SaveQueue};
use crate::stores::user_prefs::{BlobSlot, BoxFuture, PrefsBlob, MAX_RECENT_TRADES, MOSTRO_SLOT};

/// Unified Mostro preference blob.
///
/// Serialized to JSON, encrypted via NIP-44 to self using the **Mostro
/// identity key** (a separate NIP-06 keypair, always available locally —
/// see `private_app_data.rs`). Published as kind 30078 with d-tag
/// `nostr.blue/p2p`.
///
/// ## Trade history bounding
///
/// Trade history is bounded to [`MAX_RECENT_TRADES`] (50) most-recent
/// entries by `updated_at`. Older trades spill to
/// `nostr.blue/p2p/trades-archive` (a separate addressable event with the
/// same encryption). This keeps the active blob small enough to stay well
/// under common relay size caps (64–256 KB). The `archive_cursor` field
/// points at the archival spillover event for lazy loading.
///
/// ## Forward compatibility
///
/// Every field uses `#[serde(default)]` so blobs written by older versions
/// deserialize correctly.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MostroPrefsBlob {
    /// Schema version.
    #[serde(default = "default_version")]
    pub version: u32,

    /// Mostro user settings (fiat currency, notification toggles, etc.).
    #[serde(default)]
    pub settings: MostroSettings,

    /// Mostro daemon config (which daemon the user is on).
    /// `None` if no daemon selected.
    #[serde(default)]
    pub node_config: Option<MostroNodeConfig>,

    /// Most-recent trades (bounded to [`MAX_RECENT_TRADES`]), sorted by
    /// `updated_at` descending. Older trades are archived.
    #[serde(default)]
    pub recent_trades: Vec<Trade>,

    /// Cursor pointing at the archival spillover event.
    /// Format: `"<created_at>:<event_id>"`. `None` if no spillover.
    #[serde(default)]
    pub archive_cursor: Option<String>,

    /// Durable "orders I created/took" ledger — survives TRADES cache wipes
    /// and records order_ids/trade_indices for recovery. Newest first,
    /// bounded. `#[serde(default)]` for forward compat with older blobs.
    #[serde(default)]
    pub creation_ledger: Vec<CreationLedgerEntry>,

    /// Recent Mostro notifications synced via the unified blob (replacing
    /// legacy standalone `nostr.blue/p2p/notifications` publishes that caused
    /// periodic external-signer popups).
    #[serde(default)]
    pub notifications: Vec<MostroNotification>,

    /// BIP-32 identity branch epoch (`m/44'/1237'/38383'/{identity_epoch}/{index}`).
    /// Default `0` is the standard cross-client path; `1+` derives a fresh Mostro
    /// identity rooted in the same 24-word Funding Key.
    #[serde(default)]
    pub identity_epoch: u32,

    /// Monotonic Lamport sequence bumped on every user-initiated identity epoch
    /// switch (including returning from Epoch #1+ back to Epoch #0) so peers
    /// order epoch transitions by `(identity_epoch_seq, identity_epoch)` without
    /// rejecting Epoch #0 returns or letting lagging Epoch #1 blobs force-revert.
    #[serde(default)]
    pub identity_epoch_seq: u64,

    /// Highest allocated BIP-32 trade index for `self.identity_epoch` (strictly
    /// scoped per epoch — NEVER merged across epochs) so multi-device clients
    /// (including Full Privacy Mode where `mostrod` does not record
    /// `users.last_trade_index`) never collide or reuse HD trade keypairs.
    #[serde(default)]
    pub last_trade_index: u32,

    /// Explicit cross-device tombstone set when the user clears their configured
    /// Mostro daemon so another device doesn't resurrect the cleared daemon.
    #[serde(default)]
    pub node_config_cleared: bool,
}

fn default_version() -> u32 {
    1
}

impl Default for MostroPrefsBlob {
    fn default() -> Self {
        Self {
            version: default_version(),
            settings: MostroSettings::default(),
            node_config: None,
            recent_trades: Vec::new(),
            archive_cursor: None,
            creation_ledger: Vec::new(),
            notifications: Vec::new(),
            identity_epoch: 0,
            identity_epoch_seq: 0,
            last_trade_index: 0,
            node_config_cleared: false,
        }
    }
}

impl MostroPrefsBlob {
    /// Bound `recent_trades` to [`MAX_RECENT_TRADES`] (50) while **always**
    /// preserving non-terminal trades, trades in active range-order chains, and
    /// trades with unsettled slashed-bond claims — ensuring high-volume traders
    /// never evict open disputes or claimable bonds from cloud sync.
    pub fn bound_trades(&mut self) -> Vec<Trade> {
        let now = crate::platform::timestamp::now_secs() as i64;
        self.bound_trades_at(now)
    }

    /// Pure testable variant of [`Self::bound_trades`] with explicit timestamp.
    ///
    /// Always ranks non-terminal, active-range-chain, and unpaid-bond-claim
    /// trades ahead of terminal history, then bounds total length to
    /// [`MAX_RECENT_TRADES`] (50) so relay payload size remains strictly capped.
    pub fn bound_trades_at(&mut self, now_secs: i64) -> Vec<Trade> {
        let snapshot = self.recent_trades.clone();
        let (mut priority, mut terminal): (Vec<Trade>, Vec<Trade>) = self
            .recent_trades
            .drain(..)
            .partition(|t| {
                !t.status.is_terminal()
                    || t.has_unpaid_bond_claim(now_secs)
                    || crate::stores::mostro::trade_store::is_in_active_range_chain(t, &snapshot)
            });

        priority.sort_compact_by_key(|b| std::cmp::Reverse(b.updated_at));
        terminal.sort_compact_by_key(|b| std::cmp::Reverse(b.updated_at));
        priority.extend(terminal);

        let spillover = if priority.len() > MAX_RECENT_TRADES {
            priority.split_off(MAX_RECENT_TRADES)
        } else {
            Vec::new()
        };
        self.recent_trades = priority;
        spillover
    }

    /// Compute the highest valid BIP-32 trade index (`<= MAX_TRADE_INDEX`)
    /// observed across a blob's `last_trade_index`, trades (`trade_index`,
    /// `next_trade_index`, `pending_rotation_index`), and `creation_ledger`.
    pub fn compute_trade_index_high_water(
        blob_last_trade_index: u32,
        trades: &[Trade],
        ledger: &[CreationLedgerEntry],
    ) -> u32 {
        let max_valid = crate::stores::mostro::keys::MAX_TRADE_INDEX;
        let clamp_valid = |idx: u32| (idx <= max_valid).then_some(idx);

        let from_blob = clamp_valid(blob_last_trade_index).unwrap_or(0);
        let from_trades = trades
            .iter()
            .flat_map(|t| {
                [
                    t.trade_index,
                    t.next_trade_index,
                    t.pending_rotation_index,
                ]
            })
            .flatten()
            .filter_map(clamp_valid)
            .max()
            .unwrap_or(0);
        let from_ledger = ledger
            .iter()
            .filter_map(|e| e.trade_index)
            .filter_map(clamp_valid)
            .max()
            .unwrap_or(0);

        from_blob.max(from_trades).max(from_ledger)
    }

    /// Merge `remote` into `local` for trades: union by `order_id`,
    /// enforcing status monotonicity, multi-device `PaymentFailed → Settled`
    /// and Cashu Track B/D `Settled → Dispute` recovery transitions, and a
    /// compile-time exhaustive 68-field `Trade` merge so no field can be
    /// silently dropped or desynchronized on multi-device sync.
    pub fn merge_trades(local: &[Trade], remote: &[Trade]) -> Vec<Trade> {
        use std::collections::HashMap;
        let mut by_order: HashMap<String, Trade> = HashMap::new();
        for t in local {
            by_order
                .entry(t.order_id.clone())
                .and_modify(|existing| *existing = merge_trade_pair(existing, t))
                .or_insert_with(|| t.clone());
        }
        for t in remote {
            by_order
                .entry(t.order_id.clone())
                .and_modify(|existing| *existing = merge_trade_pair(existing, t))
                .or_insert_with(|| t.clone());
        }
        let mut merged: Vec<Trade> = by_order.into_values().collect();
        merged.sort_compact_by_key(|b| std::cmp::Reverse(b.updated_at));
        merged
    }

    /// Pure merge of `remote` creation ledger entries into `local` (union by
    /// `(daemon_pubkey, trade_index, role)` / `(daemon_pubkey, order_id, role)`,
    /// preferring confirmed UUID entries, newest-first, capped at 200).
    pub fn merge_creation_ledger(
        local: &[CreationLedgerEntry],
        remote: &[CreationLedgerEntry],
    ) -> Vec<CreationLedgerEntry> {
        let mut merged = local.to_vec();
        for entry in remote {
            let role = entry.role;
            let idx = entry.trade_index;
            if let Some(existing) = merged.iter_mut().find(|e| {
                let same_daemon = e.daemon_pubkey.is_empty()
                    || entry.daemon_pubkey.is_empty()
                    || e.daemon_pubkey.eq_ignore_ascii_case(&entry.daemon_pubkey);
                same_daemon
                    && ((idx.is_some() && e.trade_index == idx && e.role == role)
                        || (e.order_id == entry.order_id && e.role == role))
            }) {
                if entry.confirmed && !existing.confirmed {
                    *existing = entry.clone();
                }
            } else {
                merged.push(entry.clone());
            }
        }
        merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
        merged.truncate(200);
        merged
    }

    /// Pure epoch-aware reconciliation of trades and creation ledger between
    /// local state (`local_epoch`, `local_seq`) and a remote blob
    /// (`remote_epoch`, `remote_seq`), ordered by `(identity_epoch_seq, identity_epoch)`.
    ///
    /// - `EpochOrder::Stale`: rejects the stale-epoch blob completely.
    /// - `EpochOrder::SwitchEpoch`: discards ALL prior-epoch local trades &
    ///   ledger so prior-epoch history can never resurrect into the new epoch
    ///   (including returning from Epoch #1+ back to Epoch #0).
    /// - `EpochOrder::SameEpoch`: merges local and remote normally.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reconcile_for_epoch(
        local_epoch: u32,
        local_seq: u64,
        local_trades: &[Trade],
        local_ledger: &[CreationLedgerEntry],
        remote_epoch: u32,
        remote_seq: u64,
        remote_trades: &[Trade],
        remote_ledger: &[CreationLedgerEntry],
    ) -> EpochBlobMerge {
        use crate::stores::mostro::keys::{compare_epoch_version, EpochOrder};

        match compare_epoch_version(local_epoch, local_seq, remote_epoch, remote_seq) {
            EpochOrder::Stale => EpochBlobMerge::RejectedStale,
            EpochOrder::SwitchEpoch { .. } => {
                let mut trades = remote_trades.to_vec();
                trades.sort_compact_by_key(|b| std::cmp::Reverse(b.updated_at));
                let ledger = Self::merge_creation_ledger(&[], remote_ledger);
                EpochBlobMerge::ReplacedForNewerEpoch { trades, ledger }
            }
            EpochOrder::SameEpoch { .. } => {
                let trades = if remote_trades.is_empty() {
                    local_trades.to_vec()
                } else {
                    Self::merge_trades(local_trades, remote_trades)
                };
                let ledger = if remote_ledger.is_empty() {
                    local_ledger.to_vec()
                } else {
                    Self::merge_creation_ledger(local_ledger, remote_ledger)
                };
                EpochBlobMerge::MergedSameEpoch { trades, ledger }
            }
        }
    }
}

fn non_empty_or(newer: String, older: String) -> String {
    if !newer.trim().is_empty() {
        newer
    } else if !older.trim().is_empty() {
        older
    } else {
        newer
    }
}

fn non_empty_opt_or(newer: Option<String>, older: Option<String>) -> Option<String> {
    newer
        .filter(|s| !s.trim().is_empty())
        .or_else(|| older.filter(|s| !s.trim().is_empty()))
}

fn non_zero_fiat_or(newer: String, older: String) -> String {
    let valid = |s: &str| {
        let t = s.trim();
        !t.is_empty() && t != "0"
    };
    if valid(&newer) {
        newer
    } else if valid(&older) {
        older
    } else {
        non_empty_or(newer, older)
    }
}

fn positive_i64_or(newer: Option<i64>, older: Option<i64>) -> Option<i64> {
    newer
        .filter(|&v| v > 0)
        .or_else(|| older.filter(|&v| v > 0))
        .or(newer)
        .or(older)
}

fn earliest_positive_opt(newer: Option<i64>, older: Option<i64>) -> Option<i64> {
    match (newer.filter(|&v| v > 0), older.filter(|&v| v > 0)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => newer.or(older),
    }
}

/// Atomically merge `(trade_index, my_trade_pubkey)`: higher non-zero
/// `trade_index` wins along with its own pubkey so a rotated index can never
/// pair with a stale pubkey (or vice versa).
fn merge_trade_key_pair(
    newer: (Option<u32>, Option<String>),
    older: (Option<u32>, Option<String>),
) -> (Option<u32>, Option<String>) {
    let (newer_idx, newer_pk) = newer;
    let (older_idx, older_pk) = older;
    let newer_pk = newer_pk.filter(|s| !s.trim().is_empty());
    let older_pk = older_pk.filter(|s| !s.trim().is_empty());
    let n_nz = newer_idx.filter(|&i| i > 0);
    let o_nz = older_idx.filter(|&i| i > 0);

    match (n_nz, o_nz) {
        (Some(ni), Some(oi)) => {
            if ni > oi {
                (Some(ni), newer_pk)
            } else if oi > ni {
                (Some(oi), older_pk)
            } else {
                (Some(ni), newer_pk.or(older_pk))
            }
        }
        (Some(ni), None) => (Some(ni), newer_pk),
        (None, Some(oi)) => (Some(oi), older_pk),
        (None, None) => (newer_idx.or(older_idx), newer_pk.or(older_pk)),
    }
}

/// Atomically merge `(pending_rotation_pubkey, pending_rotation_index)`.
///
/// Cleared once the trade leaves `PRETRADE_STATUSES` (`Pending | WaitingTakerBond`)
/// or once the winning `(trade_index, my_trade_pubkey)` has already reached or
/// surpassed the pending rotation target.
fn merge_pending_rotation_pair(
    final_status: TradeStatus,
    merged_trade_index: Option<u32>,
    merged_my_trade_pubkey: Option<&str>,
    newer: (Option<String>, Option<u32>),
    older: (Option<String>, Option<u32>),
) -> (Option<String>, Option<u32>) {
    if !matches!(
        final_status,
        TradeStatus::Pending | TradeStatus::WaitingTakerBond
    ) {
        return (None, None);
    }
    let valid_pair = |(pk, idx): (Option<String>, Option<u32>)| -> Option<(String, u32)> {
        let pk = pk.filter(|s| !s.trim().is_empty())?;
        let idx = idx.filter(|&i| i > 0)?;
        if merged_trade_index.is_some_and(|cur| idx <= cur) {
            return None;
        }
        if merged_my_trade_pubkey.is_some_and(|cur| cur.eq_ignore_ascii_case(&pk)) {
            return None;
        }
        Some((pk, idx))
    };
    match (valid_pair(newer), valid_pair(older)) {
        (Some((npk, nidx)), Some((opk, oidx))) => {
            if oidx > nidx {
                (Some(opk), Some(oidx))
            } else {
                (Some(npk), Some(nidx))
            }
        }
        (Some((pk, idx)), None) | (None, Some((pk, idx))) => (Some(pk), Some(idx)),
        (None, None) => (None, None),
    }
}

/// Atomically merge `(next_trade_pubkey, next_trade_index)` for range-order
/// child allocation so pubkey and index never come from mismatched sides.
fn merge_next_trade_pair(
    newer: (Option<String>, Option<u32>),
    older: (Option<String>, Option<u32>),
) -> (Option<String>, Option<u32>) {
    let valid_pair = |(pk, idx): &(Option<String>, Option<u32>)| -> Option<(String, u32)> {
        let pk = pk.as_ref().filter(|s| !s.trim().is_empty())?.clone();
        let idx = (*idx).filter(|&i| i > 0)?;
        Some((pk, idx))
    };
    match (valid_pair(&newer), valid_pair(&older)) {
        (Some((pk, idx)), _) | (None, Some((pk, idx))) => (Some(pk), Some(idx)),
        (None, None) => (non_empty_opt_or(newer.0, older.0), newer.1.or(older.1)),
    }
}

/// Union and deduplicate Cashu daemon co-signatures (`Action::CashuPmSignature`),
/// matching both exact strings and semantic `(secret, signature)` JSON payloads.
fn merge_cashu_pm_signatures(newer: Vec<String>, older: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(older.len() + newer.len());
    for sig in older.into_iter().chain(newer) {
        if sig.trim().is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<mostro_core::prelude::CashuProofSignature>(&sig).ok();
        let dup = out.iter().any(|existing| {
            existing == &sig
                || parsed.as_ref().is_some_and(|p| {
                    serde_json::from_str::<mostro_core::prelude::CashuProofSignature>(existing)
                        .ok()
                        .is_some_and(|e| e.secret == p.secret && e.signature == p.signature)
                })
        });
        if !dup {
            out.push(sig);
        }
    }
    out
}

/// Compile-time exhaustive 68-field merge of two snapshots of the same `Trade`.
///
/// Both `newer` and `older` are destructured WITHOUT a `..` wildcard, so adding
/// any future field to [`Trade`] fails compilation until an explicit merge rule
/// is written here.
fn merge_trade_pair(local: &Trade, remote: &Trade) -> Trade {
    let (newer, older) = if remote.updated_at >= local.updated_at {
        (remote.clone(), local.clone())
    } else {
        (local.clone(), remote.clone())
    };

    let Trade {
        order_id: newer_order_id,
        d_tag: newer_d_tag,
        maker_pubkey: newer_maker_pubkey,
        my_trade_pubkey: newer_my_trade_pubkey,
        counterparty_pubkey: newer_counterparty_pubkey,
        solver_pubkey: newer_solver_pubkey,
        last_request_id: newer_last_request_id,
        role: newer_role,
        kind: newer_kind,
        fiat_amount: newer_fiat_amount,
        fiat_code: newer_fiat_code,
        sats_amount: newer_sats_amount,
        buyer_net_sats: newer_buyer_net_sats,
        seller_total_sats: newer_seller_total_sats,
        premium: newer_premium,
        payment_methods: newer_payment_methods,
        status: newer_status,
        created_at: newer_created_at,
        updated_at: newer_updated_at,
        trade_index: newer_trade_index,
        pending_hold_invoice: newer_pending_hold_invoice,
        my_payout_invoice: newer_my_payout_invoice,
        needs_bond_invoice: newer_needs_bond_invoice,
        needs_bond_payout: newer_needs_bond_payout,
        bond_payout_amount_sats: newer_bond_payout_amount_sats,
        bond_payout_accepted: newer_bond_payout_accepted,
        bond_payout_completed: newer_bond_payout_completed,
        terminal_at: newer_terminal_at,
        counterparty_reputation: newer_counterparty_reputation,
        payer_declaration_hash: newer_payer_declaration_hash,
        payer_declared_by_me: newer_payer_declared_by_me,
        payer_history: newer_payer_history,
        cashu_escrow_locked: newer_cashu_escrow_locked,
        cashu_escrow_token: newer_cashu_escrow_token,
        cashu_fee_token: newer_cashu_fee_token,
        note: newer_note,
        min_fiat: newer_min_fiat,
        max_fiat: newer_max_fiat,
        dispute_id: newer_dispute_id,
        payment_failed_attempts: newer_payment_failed_attempts,
        payment_failed_retries_interval: newer_payment_failed_retries_interval,
        payment_failed_reason: newer_payment_failed_reason,
        payout_proof: newer_payout_proof,
        privacy_mode: newer_privacy_mode,
        rated: newer_rated,
        my_rating: newer_my_rating,
        fiat_was_sent: newer_fiat_was_sent,
        is_bond_invoice: newer_is_bond_invoice,
        bond_slashed_at: newer_bond_slashed_at,
        bond_payout_deadline: newer_bond_payout_deadline,
        cancel_initiator: newer_cancel_initiator,
        parent_order_id: newer_parent_order_id,
        child_order_id: newer_child_order_id,
        next_trade_pubkey: newer_next_trade_pubkey,
        next_trade_index: newer_next_trade_index,
        daemon_pubkey: newer_daemon_pubkey,
        daemon_relays: newer_daemon_relays,
        expires_at: newer_expires_at,
        pending_rotation_pubkey: newer_pending_rotation_pubkey,
        pending_rotation_index: newer_pending_rotation_index,
        cashu_mint_url: newer_cashu_mint_url,
        cashu_pm_signatures: newer_cashu_pm_signatures,
        scruple_receive_address: newer_scruple_receive_address,
        scruple_txid: newer_scruple_txid,
        fixed_price_sats: newer_fixed_price_sats,
        daemon_fee_rate: newer_daemon_fee_rate,
        pending_payout_invoice: newer_pending_payout_invoice,
        add_invoice_drift_warning: newer_add_invoice_drift_warning,
    } = newer;

    let Trade {
        order_id: older_order_id,
        d_tag: older_d_tag,
        maker_pubkey: older_maker_pubkey,
        my_trade_pubkey: older_my_trade_pubkey,
        counterparty_pubkey: older_counterparty_pubkey,
        solver_pubkey: older_solver_pubkey,
        last_request_id: older_last_request_id,
        role: older_role,
        kind: older_kind,
        fiat_amount: older_fiat_amount,
        fiat_code: older_fiat_code,
        sats_amount: older_sats_amount,
        buyer_net_sats: older_buyer_net_sats,
        seller_total_sats: older_seller_total_sats,
        premium: older_premium,
        payment_methods: older_payment_methods,
        status: older_status,
        created_at: older_created_at,
        updated_at: older_updated_at,
        trade_index: older_trade_index,
        pending_hold_invoice: older_pending_hold_invoice,
        my_payout_invoice: older_my_payout_invoice,
        needs_bond_invoice: older_needs_bond_invoice,
        needs_bond_payout: older_needs_bond_payout,
        bond_payout_amount_sats: older_bond_payout_amount_sats,
        bond_payout_accepted: older_bond_payout_accepted,
        bond_payout_completed: older_bond_payout_completed,
        terminal_at: older_terminal_at,
        counterparty_reputation: older_counterparty_reputation,
        payer_declaration_hash: older_payer_declaration_hash,
        payer_declared_by_me: older_payer_declared_by_me,
        payer_history: older_payer_history,
        cashu_escrow_locked: older_cashu_escrow_locked,
        cashu_escrow_token: older_cashu_escrow_token,
        cashu_fee_token: older_cashu_fee_token,
        note: older_note,
        min_fiat: older_min_fiat,
        max_fiat: older_max_fiat,
        dispute_id: older_dispute_id,
        payment_failed_attempts: older_payment_failed_attempts,
        payment_failed_retries_interval: older_payment_failed_retries_interval,
        payment_failed_reason: older_payment_failed_reason,
        payout_proof: older_payout_proof,
        privacy_mode: older_privacy_mode,
        rated: older_rated,
        my_rating: older_my_rating,
        fiat_was_sent: older_fiat_was_sent,
        is_bond_invoice: older_is_bond_invoice,
        bond_slashed_at: older_bond_slashed_at,
        bond_payout_deadline: older_bond_payout_deadline,
        cancel_initiator: older_cancel_initiator,
        parent_order_id: older_parent_order_id,
        child_order_id: older_child_order_id,
        next_trade_pubkey: older_next_trade_pubkey,
        next_trade_index: older_next_trade_index,
        daemon_pubkey: older_daemon_pubkey,
        daemon_relays: older_daemon_relays,
        expires_at: older_expires_at,
        pending_rotation_pubkey: older_pending_rotation_pubkey,
        pending_rotation_index: older_pending_rotation_index,
        cashu_mint_url: older_cashu_mint_url,
        cashu_pm_signatures: older_cashu_pm_signatures,
        scruple_receive_address: older_scruple_receive_address,
        scruple_txid: older_scruple_txid,
        fixed_price_sats: older_fixed_price_sats,
        daemon_fee_rate: older_daemon_fee_rate,
        pending_payout_invoice: older_pending_payout_invoice,
        add_invoice_drift_warning: older_add_invoice_drift_warning,
    } = older;

    let role = if newer_kind.trim().is_empty() && !older_kind.trim().is_empty() {
        older_role
    } else {
        newer_role
    };
    let kind = non_empty_or(newer_kind, older_kind);

    let cashu_mint_url = non_empty_opt_or(newer_cashu_mint_url, older_cashu_mint_url);
    let is_cashu_escrow = cashu_mint_url.is_some();

    let newer_payment_failed_cleared = newer_payment_failed_attempts.is_none()
        && newer_payment_failed_retries_interval.is_none()
        && newer_payment_failed_reason
            .as_deref()
            .is_none_or(|s| s.trim().is_empty());
    let allow_invoice_updated_recovery = older_status == TradeStatus::PaymentFailed
        && newer_status == TradeStatus::Settled
        && newer_payment_failed_cleared
        && (newer_updated_at > older_updated_at
            || (newer_my_payout_invoice.is_some()
                && newer_my_payout_invoice.as_deref() != older_my_payout_invoice.as_deref()));

    let transition_allowed =
        crate::stores::mostro::trade_store::is_status_transition_allowed_for_trade_with_flags(
            role,
            &kind,
            &older_status,
            &newer_status,
            StatusTransitionOptions {
                allow_payment_failed_recovery: false,
                allow_invoice_updated_recovery,
                is_cashu_escrow,
            },
        );
    let status = if transition_allowed {
        newer_status
    } else {
        older_status
    };

    // Maker-republished `Pending` transition (taker timed out or maker bond
    // settled): clear stale transient taker/hold/payer fields while preserving
    // maker identity, order terms, bond-payout claims, and fund-safety fields.
    let republished_pending = role == TradeRole::Maker
        && status == TradeStatus::Pending
        && newer_status == TradeStatus::Pending
        && matches!(
            older_status,
            TradeStatus::WaitingBond
                | TradeStatus::WaitingMakerBond
                | TradeStatus::WaitingTakerBond
                | TradeStatus::WaitingBuyerInvoice
                | TradeStatus::WaitingSellerToPay
        );

    let (trade_index, my_trade_pubkey) = merge_trade_key_pair(
        (newer_trade_index, newer_my_trade_pubkey),
        (older_trade_index, older_my_trade_pubkey),
    );
    let maker_pubkey = if role == TradeRole::Maker {
        if let Some(ref pk) = my_trade_pubkey {
            pk.clone()
        } else {
            non_empty_or(newer_maker_pubkey, older_maker_pubkey)
        }
    } else {
        non_empty_or(newer_maker_pubkey, older_maker_pubkey)
    };

    let (pending_rotation_pubkey, pending_rotation_index) = merge_pending_rotation_pair(
        status,
        trade_index,
        my_trade_pubkey.as_deref(),
        (newer_pending_rotation_pubkey, newer_pending_rotation_index),
        (older_pending_rotation_pubkey, older_pending_rotation_index),
    );
    let (next_trade_pubkey, next_trade_index) = merge_next_trade_pair(
        (newer_next_trade_pubkey, newer_next_trade_index),
        (older_next_trade_pubkey, older_next_trade_index),
    );

    let bond_payout_completed = newer_bond_payout_completed || older_bond_payout_completed;
    let needs_bond_payout =
        !bond_payout_completed && (newer_needs_bond_payout || older_needs_bond_payout);
    // NEVER `|=` `bond_payout_accepted`: a newer snapshot with `false` represents
    // Phase 4.5 LND retry-exhaustion re-arming (`Action::AddBondInvoice`), which
    // must override a prior `true`. On equal timestamps where `newer` is a sparse
    // snapshot with no bond-claim state at all, preserve `older`'s accepted state.
    let bond_payout_accepted = if bond_payout_completed {
        true
    } else if newer_updated_at == older_updated_at
        && !newer_needs_bond_payout
        && older_needs_bond_payout
    {
        older_bond_payout_accepted
    } else {
        newer_bond_payout_accepted
    };

    let needs_bond_invoice = if republished_pending || bond_payout_completed {
        false
    } else {
        newer_needs_bond_invoice || older_needs_bond_invoice
    };

    let terminal_at = if status.is_terminal() {
        earliest_positive_opt(newer_terminal_at, older_terminal_at)
    } else {
        None
    };

    let cashu_escrow_locked =
        if newer_cashu_escrow_locked == Some(true) || older_cashu_escrow_locked == Some(true) {
            Some(true)
        } else {
            newer_cashu_escrow_locked.or(older_cashu_escrow_locked)
        };
    let cashu_escrow_token = non_empty_opt_or(newer_cashu_escrow_token, older_cashu_escrow_token);
    let cashu_fee_token = non_empty_opt_or(newer_cashu_fee_token, older_cashu_fee_token);
    let cashu_pm_signatures =
        merge_cashu_pm_signatures(newer_cashu_pm_signatures, older_cashu_pm_signatures);
    let payout_proof = newer_payout_proof.or(older_payout_proof);
    let scruple_receive_address =
        non_empty_opt_or(newer_scruple_receive_address, older_scruple_receive_address);
    let scruple_txid = non_empty_opt_or(newer_scruple_txid, older_scruple_txid);

    let (payment_failed_attempts, payment_failed_retries_interval, payment_failed_reason) =
        if status == TradeStatus::PaymentFailed {
            (
                newer_payment_failed_attempts.or(older_payment_failed_attempts),
                newer_payment_failed_retries_interval.or(older_payment_failed_retries_interval),
                non_empty_opt_or(newer_payment_failed_reason, older_payment_failed_reason),
            )
        } else {
            (None, None, None)
        };

    let my_rating = newer_my_rating.or(older_my_rating);
    let rated = newer_rated || older_rated || my_rating.is_some();

    let privacy_mode = if newer_trade_index.is_some_and(|i| i > 0) && older_trade_index.is_none() {
        newer_privacy_mode
    } else if older_trade_index.is_some_and(|i| i > 0) && newer_trade_index.is_none() {
        older_privacy_mode
    } else {
        newer_privacy_mode || older_privacy_mode
    };

    let pending_payout_invoice = if republished_pending
        || status == TradeStatus::Success
        || (allow_invoice_updated_recovery && newer_pending_payout_invoice.is_none())
    {
        None
    } else {
        non_empty_opt_or(newer_pending_payout_invoice, older_pending_payout_invoice)
    };

    let cancel_initiator = if republished_pending
        || matches!(
            status,
            TradeStatus::FiatSent | TradeStatus::Settled | TradeStatus::Success
        ) {
        None
    } else {
        newer_cancel_initiator.or(older_cancel_initiator)
    };

    Trade {
        order_id: non_empty_or(newer_order_id, older_order_id),
        d_tag: non_empty_or(newer_d_tag, older_d_tag),
        maker_pubkey,
        my_trade_pubkey,
        counterparty_pubkey: if republished_pending {
            None
        } else {
            non_empty_opt_or(newer_counterparty_pubkey, older_counterparty_pubkey)
        },
        solver_pubkey: non_empty_opt_or(newer_solver_pubkey, older_solver_pubkey),
        last_request_id: newer_last_request_id.or(older_last_request_id),
        role,
        kind,
        fiat_amount: non_zero_fiat_or(newer_fiat_amount, older_fiat_amount),
        fiat_code: non_empty_or(newer_fiat_code, older_fiat_code),
        sats_amount: positive_i64_or(newer_sats_amount, older_sats_amount),
        buyer_net_sats: if republished_pending {
            None
        } else {
            positive_i64_or(newer_buyer_net_sats, older_buyer_net_sats)
        },
        seller_total_sats: if republished_pending {
            None
        } else {
            positive_i64_or(newer_seller_total_sats, older_seller_total_sats)
        },
        premium: if newer_premium != 0.0 {
            newer_premium
        } else {
            older_premium
        },
        payment_methods: if !newer_payment_methods.is_empty() {
            newer_payment_methods
        } else {
            older_payment_methods
        },
        status,
        created_at: if newer_created_at > 0 && older_created_at > 0 {
            newer_created_at.min(older_created_at)
        } else {
            newer_created_at.max(older_created_at)
        },
        updated_at: newer_updated_at.max(older_updated_at),
        trade_index,
        pending_hold_invoice: if republished_pending {
            None
        } else {
            non_empty_opt_or(newer_pending_hold_invoice, older_pending_hold_invoice)
        },
        my_payout_invoice: if republished_pending {
            None
        } else {
            non_empty_opt_or(newer_my_payout_invoice, older_my_payout_invoice)
        },
        needs_bond_invoice,
        needs_bond_payout,
        bond_payout_amount_sats: positive_i64_or(
            newer_bond_payout_amount_sats,
            older_bond_payout_amount_sats,
        ),
        bond_payout_accepted,
        bond_payout_completed,
        terminal_at,
        counterparty_reputation: if republished_pending {
            None
        } else {
            newer_counterparty_reputation.or(older_counterparty_reputation)
        },
        payer_declaration_hash: if republished_pending {
            None
        } else {
            non_empty_opt_or(newer_payer_declaration_hash, older_payer_declaration_hash)
        },
        payer_declared_by_me: if republished_pending {
            false
        } else {
            newer_payer_declared_by_me || older_payer_declared_by_me
        },
        payer_history: if republished_pending {
            None
        } else {
            newer_payer_history.or(older_payer_history)
        },
        cashu_escrow_locked,
        cashu_escrow_token,
        cashu_fee_token,
        note: non_empty_opt_or(newer_note, older_note),
        min_fiat: newer_min_fiat.or(older_min_fiat),
        max_fiat: newer_max_fiat.or(older_max_fiat),
        dispute_id: non_empty_opt_or(newer_dispute_id, older_dispute_id),
        payment_failed_attempts,
        payment_failed_retries_interval,
        payment_failed_reason,
        payout_proof,
        privacy_mode,
        rated,
        my_rating,
        fiat_was_sent: if republished_pending {
            false
        } else {
            newer_fiat_was_sent || older_fiat_was_sent
        },
        is_bond_invoice: if republished_pending {
            None
        } else {
            newer_is_bond_invoice.or(older_is_bond_invoice)
        },
        bond_slashed_at: newer_bond_slashed_at.or(older_bond_slashed_at),
        bond_payout_deadline: newer_bond_payout_deadline.or(older_bond_payout_deadline),
        cancel_initiator,
        parent_order_id: non_empty_opt_or(newer_parent_order_id, older_parent_order_id),
        child_order_id: non_empty_opt_or(newer_child_order_id, older_child_order_id),
        next_trade_pubkey,
        next_trade_index,
        daemon_pubkey: non_empty_or(newer_daemon_pubkey, older_daemon_pubkey),
        daemon_relays: if !newer_daemon_relays.is_empty() {
            newer_daemon_relays
        } else {
            older_daemon_relays
        },
        expires_at: positive_i64_or(newer_expires_at, older_expires_at),
        pending_rotation_pubkey,
        pending_rotation_index,
        cashu_mint_url,
        cashu_pm_signatures,
        scruple_receive_address,
        scruple_txid,
        fixed_price_sats: positive_i64_or(newer_fixed_price_sats, older_fixed_price_sats),
        daemon_fee_rate: newer_daemon_fee_rate.or(older_daemon_fee_rate),
        pending_payout_invoice,
        add_invoice_drift_warning: if republished_pending {
            None
        } else {
            non_empty_opt_or(
                newer_add_invoice_drift_warning,
                older_add_invoice_drift_warning,
            )
        },
    }
}

/// Pure outcome of reconciling local vs remote `MostroPrefsBlob` epochs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EpochBlobMerge {
    RejectedStale,
    ReplacedForNewerEpoch {
        trades: Vec<Trade>,
        ledger: Vec<CreationLedgerEntry>,
    },
    MergedSameEpoch {
        trades: Vec<Trade>,
        ledger: Vec<CreationLedgerEntry>,
    },
}

/// This blob's save queue (see [`super::save`]).
static QUEUE: SaveQueue<MostroPrefsBlob> = SaveQueue::new();

impl PrefsBlob for MostroPrefsBlob {
    const SLOT: BlobSlot = MOSTRO_SLOT;

    /// Snapshot the current Mostro-related GlobalSignals into a
    /// [`MostroPrefsBlob`].
    fn snapshot() -> Self {
        let settings = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.peek().clone();
        let node_config =
            crate::stores::mostro::node_config::MOSTRO_NODE_CONFIG.peek().clone();
        // Clone the whole store and let `bound_trades` sort + cap: taking the
        // first [`MAX_RECENT_TRADES`] entries in storage order (as before) can
        // drop the newest trades when the store is not sorted.
        let recent_trades = crate::stores::mostro::trade_store::TRADES.peek().clone();
        let creation_ledger = crate::stores::mostro::creation_ledger::CREATION_LEDGER
            .peek()
            .clone();
        let notifications = crate::stores::mostro::notification_store::NOTIFICATIONS
            .peek()
            .clone();
        let identity_epoch = crate::stores::mostro::keys::current_identity_epoch();
        let identity_epoch_seq = crate::stores::mostro::keys::current_identity_epoch_seq();
        // Compute `last_trade_index` BEFORE `bound_trades()` so high-index
        // spilled trades still advance peers' key allocation floor on this epoch.
        let last_trade_index = Self::compute_trade_index_high_water(
            crate::stores::mostro::keys::current_last_allocated_trade_index(),
            &recent_trades,
            &creation_ledger,
        );
        let node_config_cleared = node_config.is_none()
            && crate::stores::mostro::node_config::is_node_config_cleared();

        let mut blob = MostroPrefsBlob {
            version: 1,
            settings,
            node_config,
            recent_trades,
            archive_cursor: carry_forward_archive_cursor(),
            creation_ledger,
            notifications,
            identity_epoch,
            identity_epoch_seq,
            last_trade_index,
            node_config_cleared,
        };
        // Active, range-chain, and unpaid-bond trades are always retained;
        // remaining terminal trades cap at `MAX_RECENT_TRADES`.
        let _spillover = blob.bound_trades();
        blob
    }

    /// Apply the Mostro blob to existing per-store GlobalSignals.
    fn apply(&self, source: BlobSource) {
        use crate::stores::mostro::keys::{compare_epoch_version, EpochOrder, EpochSyncOutcome};

        // Guard plaintext `BlobSource::Cache` bootstrap: `sanitized_for_local_cache`
        // intentionally strips trades/ledger/notifications/last_trade_index, and a
        // stale cache entry from before an Epoch #0 return MUST NEVER switch epochs,
        // mutate `identity_epoch_seq`/`trade_index`, or wipe the encrypted local trade
        // cache. Only bootstrap UI settings & daemon selection when the cached epoch
        // matches local and is not stale.
        if source == BlobSource::Cache {
            let local_epoch = crate::stores::mostro::keys::current_identity_epoch();
            let local_seq = crate::stores::mostro::keys::current_identity_epoch_seq();
            if !matches!(
                compare_epoch_version(
                    local_epoch,
                    local_seq,
                    self.identity_epoch,
                    self.identity_epoch_seq,
                ),
                EpochOrder::SameEpoch { .. }
            ) {
                log::debug!(
                    "apply (mostro): ignored non-matching cached blob (cache epoch={} seq={}, local epoch={} seq={})",
                    self.identity_epoch,
                    self.identity_epoch_seq,
                    local_epoch,
                    local_seq,
                );
                return;
            }
            crate::stores::ui::p2p_settings::apply_from_blob(self.settings.clone());
            if let Some(ref cfg) = self.node_config {
                crate::stores::mostro::node_config::apply_from_blob(cfg.clone());
            } else if self.node_config_cleared {
                crate::stores::mostro::node_config::apply_cleared_from_blob();
            }
            return;
        }

        // Capture local `(epoch, seq)` BEFORE `apply_epoch_from_blob` mutates them
        // so `reconcile_for_epoch` sees the exact transition direction.
        let local_epoch_before = crate::stores::mostro::keys::current_identity_epoch();
        let local_seq_before = crate::stores::mostro::keys::current_identity_epoch_seq();

        // Sync BIP-32 identity epoch before applying session caches.
        // Reject stale `(seq, epoch)` blobs completely; when switching branches
        // (including returning to Epoch #0 with a higher `identity_epoch_seq`),
        // `apply_epoch_from_blob` wipes prior-epoch caches first so prior-epoch
        // trades/ledger/notifications can never resurrect into the new epoch.
        let epoch_outcome = crate::stores::mostro::keys::apply_epoch_from_blob(
            self.identity_epoch,
            self.identity_epoch_seq,
        );
        if matches!(epoch_outcome, EpochSyncOutcome::RejectedStale { .. }) {
            log::debug!(
                "apply (mostro): ignored stale-epoch blob from {:?} (remote epoch={} seq={}, local epoch={} seq={})",
                source,
                self.identity_epoch,
                self.identity_epoch_seq,
                local_epoch_before,
                local_seq_before,
            );
            return;
        }

        // Settings (writes encrypted per-account cache + sanitized boot cache).
        crate::stores::ui::p2p_settings::apply_from_blob(self.settings.clone());

        // Node config (also seeds `KNOWN_DAEMONS`, and honors cross-device clear tombstone).
        if let Some(ref cfg) = self.node_config {
            crate::stores::mostro::node_config::apply_from_blob(cfg.clone());
        } else if self.node_config_cleared {
            crate::stores::mostro::node_config::apply_cleared_from_blob();
        }

        // Never merge remote trades/ledger/notifications or sync `last_trade_index`
        // across mismatched epochs if switching epochs failed (e.g. keys locked).
        if matches!(epoch_outcome, EpochSyncOutcome::Failed { .. }) {
            log::warn!(
                "apply (mostro): skipping session-data merge from {:?} after epoch sync failure (remote epoch={} seq={})",
                source,
                self.identity_epoch,
                self.identity_epoch_seq,
            );
            return;
        }

        let switched_epoch = matches!(epoch_outcome, EpochSyncOutcome::Advanced { .. });
        let local_trades = if switched_epoch {
            Vec::new()
        } else {
            crate::stores::mostro::trade_store::TRADES.peek().clone()
        };
        let local_ledger = if switched_epoch {
            Vec::new()
        } else {
            crate::stores::mostro::creation_ledger::CREATION_LEDGER
                .peek()
                .clone()
        };

        let high_water = match MostroPrefsBlob::reconcile_for_epoch(
            local_epoch_before,
            local_seq_before,
            &local_trades,
            &local_ledger,
            self.identity_epoch,
            self.identity_epoch_seq,
            &self.recent_trades,
            &self.creation_ledger,
        ) {
            EpochBlobMerge::RejectedStale => return,
            EpochBlobMerge::ReplacedForNewerEpoch { trades, ledger } => {
                // Strictly scoped to `self.identity_epoch` (zero prior-epoch trades/ledger).
                let hw = Self::compute_trade_index_high_water(
                    self.last_trade_index,
                    &trades,
                    &ledger,
                );
                crate::stores::mostro::trade_store::replace_all_trades(trades);
                *crate::stores::mostro::creation_ledger::CREATION_LEDGER.write() = ledger;
                hw
            }
            EpochBlobMerge::MergedSameEpoch { trades, ledger } => {
                let hw = Self::compute_trade_index_high_water(
                    self.last_trade_index,
                    &trades,
                    &ledger,
                );
                if !self.recent_trades.is_empty() {
                    crate::stores::mostro::trade_store::replace_all_trades(trades);
                }
                if !self.creation_ledger.is_empty() {
                    *crate::stores::mostro::creation_ledger::CREATION_LEDGER.write() = ledger;
                }
                hw
            }
        };

        // Advance the active epoch's monotonic trade_index past every index
        // observed in `blob.last_trade_index`, merged trades (`trade_index`,
        // `next_trade_index`, `pending_rotation_index`), and `creation_ledger`.
        if high_water > 0
            && let Err(e) = crate::stores::mostro::keys::sync_trade_index_locked(high_water)
        {
            log::warn!(
                "apply (mostro): failed to sync trade_index high-water {high_water} for epoch {}: {e}",
                self.identity_epoch
            );
        }

        // Notifications — on `Advanced`, prior-epoch notifications were wiped by
        // `apply_epoch_from_blob`, so `merge_from_blob` only populates the new epoch's.
        if !self.notifications.is_empty() {
            crate::stores::mostro::notification_store::merge_from_blob(self.notifications.clone());
        }

        log::debug!(
            "apply (mostro): applied from {:?} (epoch_outcome={:?}, epoch={} seq={}, high_water={}, {} trades, node_config={}, ledger={})",
            source,
            epoch_outcome,
            self.identity_epoch,
            self.identity_epoch_seq,
            high_water,
            self.recent_trades.len(),
            self.node_config.is_some(),
            self.creation_ledger.len()
        );
    }

    fn seal(&self) -> BoxFuture<Result<nostr::event::EventBuilder, String>> {
        let blob = self.clone();
        let d_tag = Self::SLOT.d_tag;
        Box::pin(async move { encrypt::build_encrypted_mostro_event_builder(d_tag, &blob) })
    }

    fn open(content: String) -> BoxFuture<Result<Self, String>> {
        Box::pin(async move { encrypt::decrypt_from_self_mostro(&content) })
    }

    /// Strip sensitive P2P trade history, invoices, notifications, creation
    /// ledger, and sensitive payout addresses before writing the plaintext
    /// `platform::storage` cache; retain only sanitized UI settings, node
    /// config, and the archive cursor.
    fn sanitized_for_local_cache(&self) -> Self {
        Self {
            version: self.version,
            settings: self.settings.sanitized_for_plaintext_cache(),
            node_config: self.node_config.clone(),
            recent_trades: Vec::new(),
            archive_cursor: self.archive_cursor.clone(),
            creation_ledger: Vec::new(),
            notifications: Vec::new(),
            identity_epoch: self.identity_epoch,
            identity_epoch_seq: self.identity_epoch_seq,
            last_trade_index: 0,
            node_config_cleared: self.node_config_cleared,
        }
    }

    fn queue() -> Queue<Self> {
        &QUEUE
    }
}

/// Pick the archival-spillover cursor to write into a fresh snapshot.
///
/// `archive_cursor` is wire-format-only today: nothing publishes
/// `nostr.blue/p2p/trades-archive`, so there is no signal to read. Rather
/// than resetting it to `None` on every save (which would clobber a cursor
/// another client set), carry forward the value from the last relay-loaded
/// blob — the loader caches it per pubkey under the slot's cache prefix.
fn carry_forward_archive_cursor() -> Option<String> {
    let pubkey = crate::stores::nostr_client::get_cached_pubkey().ok()?;
    let cache_key = format!("{}{pubkey}", MOSTRO_SLOT.cache_prefix);
    archive_cursor_from_cache(crate::platform::storage::get::<String>(&cache_key).ok())
}

/// Pure: extract `archive_cursor` from a cached blob JSON (if any).
pub(crate) fn archive_cursor_from_cache(cached_json: Option<String>) -> Option<String> {
    cached_json
        .and_then(|json| serde_json::from_str::<MostroPrefsBlob>(&json).ok())
        .and_then(|blob| blob.archive_cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_cursor_is_carried_forward_from_the_cached_blob() {
        let blob = MostroPrefsBlob {
            archive_cursor: Some("1700000000:abc".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&blob).expect("serialize");
        assert_eq!(
            archive_cursor_from_cache(Some(json)),
            Some("1700000000:abc".to_string())
        );
        assert_eq!(archive_cursor_from_cache(Some("not json".to_string())), None);
        assert_eq!(archive_cursor_from_cache(None), None);
    }

    #[test]
    fn mostro_blob_persists_node_config_cleared_and_identity_epoch_and_merges_by_kind() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let blob = MostroPrefsBlob {
            identity_epoch: 3,
            node_config_cleared: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&blob).unwrap();
        let parsed: MostroPrefsBlob = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.identity_epoch, 3);
        assert!(parsed.node_config_cleared);
        let sanitized = parsed.sanitized_for_local_cache();
        assert_eq!(sanitized.identity_epoch, 3);
        assert!(sanitized.node_config_cleared);

        // Buy order: WaitingSellerToPay (rank 1) -> WaitingBuyerInvoice (rank 2) must advance on merge (`H8`).
        let mut local = crate::stores::mostro::trade_store::Trade::new_pending(
            "11111111-1111-1111-1111-111111111111".to_string(),
            "daemon".to_string(),
            "maker".to_string(),
            crate::stores::mostro::trade_store::TradeRole::Maker,
            "buy".to_string(),
            "100".to_string(),
            "USD".to_string(),
            Some(100_000),
            0.0,
            vec!["Wise".to_string()],
            Some(1),
        );
        local.created_at = 100;
        local.updated_at = 100;
        local.status = crate::stores::mostro::trade_store::TradeStatus::WaitingSellerToPay;
        let mut remote = local.clone();
        remote.status = crate::stores::mostro::trade_store::TradeStatus::WaitingBuyerInvoice;
        remote.updated_at = 200;

        let merged = MostroPrefsBlob::merge_trades(&[local], &[remote]);
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].status,
            crate::stores::mostro::trade_store::TradeStatus::WaitingBuyerInvoice
        );
    }

    #[test]
    fn reconcile_for_epoch_discards_prior_epoch_on_advance_and_rejects_stale_epoch() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let make_trade = |id: &str, updated_at: i64| {
            let mut t = crate::stores::mostro::trade_store::Trade::new_pending(
                id.to_string(),
                "daemon".to_string(),
                "maker".to_string(),
                crate::stores::mostro::trade_store::TradeRole::Maker,
                "sell".to_string(),
                "100".to_string(),
                "USD".to_string(),
                Some(100_000),
                0.0,
                vec!["Wise".to_string()],
                Some(1),
            );
            t.created_at = updated_at;
            t.updated_at = updated_at;
            t
        };
        let make_ledger = |id: &str, trade_index: u32, created_at: i64| CreationLedgerEntry {
            order_id: id.to_string(),
            role: crate::stores::mostro::trade_store::TradeRole::Maker,
            kind: "sell".to_string(),
            trade_index: Some(trade_index),
            privacy_mode: false,
            my_trade_pubkey: None,
            daemon_pubkey: "daemon".to_string(),
            created_at,
            confirmed: true,
        };

        let old_trade = make_trade("epoch0-trade", 100);
        let old_ledger = make_ledger("epoch0-trade", 1, 100);
        let new_trade = make_trade("epoch1-trade", 200);
        let new_ledger = make_ledger("epoch1-trade", 2, 200);

        // Newer remote epoch (1 > 0, legacy seq=0) with empty remote trades/ledger must NOT
        // resurrect local epoch-0 trades or ledger entries.
        let adv_empty = MostroPrefsBlob::reconcile_for_epoch(
            0,
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
            1,
            0,
            &[],
            &[],
        );
        assert_eq!(
            adv_empty,
            EpochBlobMerge::ReplacedForNewerEpoch {
                trades: Vec::new(),
                ledger: Vec::new(),
            }
        );

        // Newer remote epoch (1 > 0, legacy seq=0) with epoch-1 data replaces local epoch-0 data completely.
        let adv_non_empty = MostroPrefsBlob::reconcile_for_epoch(
            0,
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
            1,
            0,
            std::slice::from_ref(&new_trade),
            std::slice::from_ref(&new_ledger),
        );
        assert_eq!(
            adv_non_empty,
            EpochBlobMerge::ReplacedForNewerEpoch {
                trades: vec![new_trade.clone()],
                ledger: vec![new_ledger.clone()],
            }
        );

        // Older remote epoch (0 < 1, legacy seq=0) must be rejected completely.
        let stale = MostroPrefsBlob::reconcile_for_epoch(
            1,
            0,
            std::slice::from_ref(&new_trade),
            std::slice::from_ref(&new_ledger),
            0,
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
        );
        assert_eq!(stale, EpochBlobMerge::RejectedStale);

        // Same epoch (1 == 1, seq=0) merges both trades and ledger as before.
        let same = MostroPrefsBlob::reconcile_for_epoch(
            1,
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
            1,
            0,
            std::slice::from_ref(&new_trade),
            std::slice::from_ref(&new_ledger),
        );
        match same {
            EpochBlobMerge::MergedSameEpoch { trades, ledger } => {
                assert_eq!(trades.len(), 2);
                assert_eq!(ledger.len(), 2);
            }
            other => panic!("expected MergedSameEpoch, got {other:?}"),
        }
    }

    #[test]
    fn merge_trades_preserves_fixed_price_sats_and_daemon_fee_rate() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let mut local = crate::stores::mostro::trade_store::Trade::new_pending(
            "22222222-2222-2222-2222-222222222222".to_string(),
            "daemon".to_string(),
            "maker".to_string(),
            crate::stores::mostro::trade_store::TradeRole::Taker,
            "sell".to_string(),
            "100".to_string(),
            "USD".to_string(),
            Some(100_000),
            0.0,
            vec!["Wise".to_string()],
            Some(2),
        );
        local.updated_at = 100;
        local.fixed_price_sats = Some(100_000);
        local.daemon_fee_rate = Some(0.006);

        let mut remote = local.clone();
        remote.updated_at = 200;
        remote.fixed_price_sats = None;
        remote.daemon_fee_rate = None;

        let merged = MostroPrefsBlob::merge_trades(&[local], &[remote]);
        assert_eq!(merged[0].fixed_price_sats, Some(100_000));
        assert_eq!(merged[0].daemon_fee_rate, Some(0.006));
    }

    fn make_test_keys(epoch: u32, epoch_seq: u64, trade_index: u32) -> crate::stores::mostro::keys::MostroKeys {
        use nostrblue_protocol::wallet_keys;
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let storage_keys = wallet_keys::derive_nostr_hd_key(
            words,
            None,
            crate::stores::mostro::keys::MOSTRO_ACCOUNT,
            0,
            0,
        )
        .unwrap();
        let identity_keys = wallet_keys::derive_nostr_hd_key(
            words,
            None,
            crate::stores::mostro::keys::MOSTRO_ACCOUNT,
            epoch,
            0,
        )
        .unwrap();
        let trade_branch = wallet_keys::NostrHdBranchKey::from_mnemonic(
            words,
            None,
            crate::stores::mostro::keys::MOSTRO_ACCOUNT,
            epoch,
        )
        .unwrap();
        crate::stores::mostro::keys::MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index,
            identity_keys,
            storage_keys,
            identity_epoch: epoch,
            identity_epoch_seq: epoch_seq,
            owner_pubkey_hex: None,
            privacy_mode: false,
            trade_branch,
        }
    }

    fn make_base_trade(order_id: &str, role: TradeRole, status: TradeStatus, updated_at: i64) -> Trade {
        let mut t = Trade::new_pending(
            order_id.to_string(),
            order_id.to_string(),
            "11".repeat(32),
            role,
            "sell".to_string(),
            "100".to_string(),
            "USD".to_string(),
            Some(100_000),
            1.5,
            vec!["Wise".to_string()],
            Some(1),
        );
        t.status = status;
        t.created_at = 1_700_000_000;
        t.updated_at = updated_at;
        t
    }

    #[test]
    fn epoch_zero_return_reconcile_and_cache_source_guard_prevent_wipe_and_cross_epoch_leak() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let ep0_trade = make_base_trade("ep0-trade", TradeRole::Maker, TradeStatus::Pending, 100);
        let ep1_trade = make_base_trade("ep1-trade", TradeRole::Maker, TradeStatus::Pending, 200);
        let ep0_ledger = CreationLedgerEntry {
            order_id: "ep0-trade".to_string(),
            role: TradeRole::Maker,
            kind: "sell".to_string(),
            trade_index: Some(4),
            privacy_mode: false,
            my_trade_pubkey: None,
            daemon_pubkey: "daemon".to_string(),
            created_at: 100,
            confirmed: true,
        };
        let ep1_ledger = CreationLedgerEntry {
            order_id: "ep1-trade".to_string(),
            role: TradeRole::Maker,
            kind: "sell".to_string(),
            trade_index: Some(9),
            privacy_mode: false,
            my_trade_pubkey: None,
            daemon_pubkey: "daemon".to_string(),
            created_at: 200,
            confirmed: true,
        };

        // 1. Device B at (epoch=1, seq=1) receives Device A's return to Epoch #0 (epoch=0, seq=2):
        //    must cleanly switch back to Epoch #0 and replace Epoch #1 trades/ledger.
        assert_eq!(
            MostroPrefsBlob::reconcile_for_epoch(
                1,
                1,
                std::slice::from_ref(&ep1_trade),
                std::slice::from_ref(&ep1_ledger),
                0,
                2,
                std::slice::from_ref(&ep0_trade),
                std::slice::from_ref(&ep0_ledger),
            ),
            EpochBlobMerge::ReplacedForNewerEpoch {
                trades: vec![ep0_trade.clone()],
                ledger: vec![ep0_ledger.clone()],
            }
        );

        // 2. Device A at (epoch=0, seq=2) rejects lagging Epoch #1 (seq=1) and legacy (seq=0).
        assert_eq!(
            MostroPrefsBlob::reconcile_for_epoch(
                0,
                2,
                std::slice::from_ref(&ep0_trade),
                std::slice::from_ref(&ep0_ledger),
                1,
                1,
                std::slice::from_ref(&ep1_trade),
                std::slice::from_ref(&ep1_ledger),
            ),
            EpochBlobMerge::RejectedStale
        );
        assert_eq!(
            MostroPrefsBlob::reconcile_for_epoch(
                0,
                2,
                std::slice::from_ref(&ep0_trade),
                std::slice::from_ref(&ep0_ledger),
                1,
                0,
                std::slice::from_ref(&ep1_trade),
                std::slice::from_ref(&ep1_ledger),
            ),
            EpochBlobMerge::RejectedStale
        );

        // 3. Fresh device at (epoch=0, seq=0) receiving (epoch=0, seq=2) merges Epoch #0 cleanly.
        let ep0_other = make_base_trade("ep0-other", TradeRole::Taker, TradeStatus::Active, 250);
        match MostroPrefsBlob::reconcile_for_epoch(
            0,
            0,
            std::slice::from_ref(&ep0_trade),
            std::slice::from_ref(&ep0_ledger),
            0,
            2,
            std::slice::from_ref(&ep0_other),
            &[],
        ) {
            EpochBlobMerge::MergedSameEpoch { trades, .. } => {
                assert_eq!(trades.len(), 2);
            }
            other => panic!("expected MergedSameEpoch, got {other:?}"),
        }

        // 4. `MostroPrefsBlob::apply` guard on `BlobSource::Cache` and stale `Relay` replay:
        //    Device A returned to Epoch #0 (seq=2, trade_index=4) with an Epoch #0 trade.
        *crate::stores::mostro::keys::MOSTRO_KEYS.write() =
            crate::stores::mostro::keys::MostroKeyState::Ready(make_test_keys(0, 2, 4));
        crate::stores::mostro::trade_store::replace_all_trades(vec![ep0_trade.clone()]);

        // Stale Epoch #1 cache blob (seq=1) with high last_trade_index=99 must NOT wipe
        // local Epoch #0 trades or contaminate Epoch #0's trade_index.
        let stale_ep1_blob = MostroPrefsBlob {
            identity_epoch: 1,
            identity_epoch_seq: 1,
            last_trade_index: 99,
            recent_trades: vec![ep1_trade.clone()],
            ..Default::default()
        };
        stale_ep1_blob.apply(BlobSource::Cache);
        assert_eq!(crate::stores::mostro::keys::current_identity_epoch(), 0);
        assert_eq!(crate::stores::mostro::keys::current_identity_epoch_seq(), 2);
        assert_eq!(crate::stores::mostro::keys::try_get().unwrap().trade_index, 4);
        assert_eq!(crate::stores::mostro::trade_store::TRADES.peek().len(), 1);
        assert_eq!(
            crate::stores::mostro::trade_store::TRADES.peek()[0].order_id,
            "ep0-trade"
        );

        // Even a higher-seq Epoch #1 sanitized plaintext cache blob MUST NOT switch epochs,
        // wipe local trades, or leak Epoch #1's last_trade_index during `BlobSource::Cache`.
        let newer_ep1_cache = MostroPrefsBlob {
            identity_epoch: 1,
            identity_epoch_seq: 5,
            last_trade_index: 77,
            recent_trades: vec![],
            ..Default::default()
        };
        newer_ep1_cache.apply(BlobSource::Cache);
        assert_eq!(crate::stores::mostro::keys::current_identity_epoch(), 0);
        assert_eq!(crate::stores::mostro::keys::current_identity_epoch_seq(), 2);
        assert_eq!(crate::stores::mostro::keys::try_get().unwrap().trade_index, 4);
        assert_eq!(crate::stores::mostro::trade_store::TRADES.peek().len(), 1);

        // Lagging Epoch #1 relay blob (seq=1) is rejected without reverting or contaminating index.
        stale_ep1_blob.apply(BlobSource::Relay);
        assert_eq!(crate::stores::mostro::keys::current_identity_epoch(), 0);
        assert_eq!(crate::stores::mostro::keys::current_identity_epoch_seq(), 2);
        assert_eq!(crate::stores::mostro::keys::try_get().unwrap().trade_index, 4);
        assert_eq!(crate::stores::mostro::trade_store::TRADES.peek().len(), 1);

        // Same-epoch `BlobSource::Cache` (epoch=0, seq=2) does NOT touch trade_index or wipe TRADES.
        let same_ep0_cache = MostroPrefsBlob {
            identity_epoch: 0,
            identity_epoch_seq: 2,
            last_trade_index: 50,
            recent_trades: vec![],
            ..Default::default()
        };
        same_ep0_cache.apply(BlobSource::Cache);
        assert_eq!(crate::stores::mostro::keys::try_get().unwrap().trade_index, 4);
        assert_eq!(crate::stores::mostro::trade_store::TRADES.peek().len(), 1);

        crate::stores::mostro::trade_store::clear_memory();
        crate::stores::mostro::keys::clear_memory();
    }

    #[test]
    fn last_trade_index_syncs_across_blob_trades_rotation_next_trade_and_ledger() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        // 1. Pure high-water checks across all 5 sources + out-of-range rejection.
        let mut t1 = make_base_trade("t1", TradeRole::Maker, TradeStatus::Pending, 100);
        t1.trade_index = Some(15);
        t1.next_trade_index = Some(19);
        t1.pending_rotation_index = Some(23);
        let ledger_entry = CreationLedgerEntry {
            order_id: "t2".to_string(),
            role: TradeRole::Taker,
            kind: "buy".to_string(),
            trade_index: Some(27),
            privacy_mode: true,
            my_trade_pubkey: None,
            daemon_pubkey: "daemon".to_string(),
            created_at: 100,
            confirmed: true,
        };
        assert_eq!(MostroPrefsBlob::compute_trade_index_high_water(12, &[], &[]), 12);
        assert_eq!(
            MostroPrefsBlob::compute_trade_index_high_water(12, &[make_base_trade("a", TradeRole::Maker, TradeStatus::Pending, 10)], &[]),
            12
        );
        assert_eq!(
            MostroPrefsBlob::compute_trade_index_high_water(12, std::slice::from_ref(&t1), &[]),
            23
        );
        assert_eq!(
            MostroPrefsBlob::compute_trade_index_high_water(12, std::slice::from_ref(&t1), std::slice::from_ref(&ledger_entry)),
            27
        );
        // Out-of-range (> MAX_TRADE_INDEX) values must be ignored safely.
        assert_eq!(
            MostroPrefsBlob::compute_trade_index_high_water(
                crate::stores::mostro::keys::MAX_TRADE_INDEX + 1,
                std::slice::from_ref(&t1),
                &[],
            ),
            23
        );

        // 2. Serde round-trip + sanitized_for_local_cache preserves epoch_seq and zeroes last_trade_index.
        let blob = MostroPrefsBlob {
            identity_epoch: 2,
            identity_epoch_seq: 4,
            last_trade_index: 17,
            ..Default::default()
        };
        let json = serde_json::to_string(&blob).unwrap();
        let decoded: MostroPrefsBlob = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.identity_epoch_seq, 4);
        assert_eq!(decoded.last_trade_index, 17);
        let sanitized = decoded.sanitized_for_local_cache();
        assert_eq!(sanitized.identity_epoch, 2);
        assert_eq!(sanitized.identity_epoch_seq, 4);
        assert_eq!(sanitized.last_trade_index, 0);

        // 3. End-to-end Device B (fresh at trade_index=1) syncing Device A's blob:
        //    must advance past blob.last_trade_index, trades' trade_index/next_trade_index/
        //    pending_rotation_index, and creation_ledger.
        *crate::stores::mostro::keys::MOSTRO_KEYS.write() =
            crate::stores::mostro::keys::MostroKeyState::Ready(make_test_keys(0, 0, 1));
        crate::stores::mostro::trade_store::clear_memory();
        crate::stores::mostro::creation_ledger::reset();

        let mut rot_trade = make_base_trade("rot", TradeRole::Maker, TradeStatus::Pending, 100);
        rot_trade.trade_index = Some(3);
        rot_trade.pending_rotation_pubkey = Some("aa".repeat(32));
        rot_trade.pending_rotation_index = Some(7);

        let mut range_trade = make_base_trade("range", TradeRole::Maker, TradeStatus::Active, 120);
        range_trade.trade_index = Some(4);
        range_trade.next_trade_pubkey = Some("bb".repeat(32));
        range_trade.next_trade_index = Some(9);

        let ledger_11 = CreationLedgerEntry {
            order_id: "privacy-order".to_string(),
            role: TradeRole::Taker,
            kind: "sell".to_string(),
            trade_index: Some(11),
            privacy_mode: true,
            my_trade_pubkey: None,
            daemon_pubkey: "daemon".to_string(),
            created_at: 130,
            confirmed: true,
        };

        let remote_blob = MostroPrefsBlob {
            identity_epoch: 0,
            identity_epoch_seq: 0,
            last_trade_index: 5,
            recent_trades: vec![rot_trade, range_trade],
            creation_ledger: vec![ledger_11],
            ..Default::default()
        };
        remote_blob.apply(BlobSource::Relay);
        assert_eq!(
            crate::stores::mostro::keys::try_get().unwrap().trade_index,
            12,
            "Device B must advance trade_index to max(5, 3, 7, 4, 9, 11) + 1 = 12"
        );

        // 4. Empty trades/ledger blob carrying only `last_trade_index: 14` (e.g. Full Privacy
        //    Mode after history aged out) must STILL advance Device B to 15.
        let lti_only_blob = MostroPrefsBlob {
            identity_epoch: 0,
            identity_epoch_seq: 0,
            last_trade_index: 14,
            ..Default::default()
        };
        lti_only_blob.apply(BlobSource::Relay);
        assert_eq!(
            crate::stores::mostro::keys::try_get().unwrap().trade_index,
            15
        );

        crate::stores::mostro::creation_ledger::reset();
        crate::stores::mostro::trade_store::clear_memory();
        crate::stores::mostro::keys::clear_memory();
    }

    #[test]
    fn merge_trades_exhaustive_preserves_all_fields_across_sparse_sync_orders() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        use crate::stores::mostro::trade_store::{
            CancelInitiator, CounterpartyReputation, PayoutProofRecord,
        };

        // Construct a rich Trade with dispute, bond-claim, counterparty chat,
        // payout-pinning, range-chain, payer-verification, Cashu, and Scruple fields set.
        let full = Trade {
            order_id: "rich-order-1".to_string(),
            d_tag: "d-rich-order-1".to_string(),
            maker_pubkey: "aa".repeat(32),
            my_trade_pubkey: Some("bb".repeat(32)),
            counterparty_pubkey: Some("cc".repeat(32)),
            solver_pubkey: Some("dd".repeat(32)),
            last_request_id: Some(42),
            role: TradeRole::Taker,
            kind: "sell".to_string(),
            fiat_amount: "250".to_string(),
            fiat_code: "EUR".to_string(),
            sats_amount: Some(300_000),
            buyer_net_sats: Some(299_100),
            seller_total_sats: Some(300_900),
            premium: 2.5,
            payment_methods: vec!["SEPA".to_string(), "Revolut".to_string()],
            status: TradeStatus::Dispute,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_500,
            trade_index: Some(6),
            pending_hold_invoice: Some("lnbc1hold".to_string()),
            my_payout_invoice: Some("lnbc1payout".to_string()),
            needs_bond_invoice: true,
            needs_bond_payout: true,
            bond_payout_amount_sats: Some(5_000),
            bond_payout_accepted: true,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: Some(CounterpartyReputation {
                rating: 4.9,
                reviews: 20,
                days: 120,
            }),
            payer_declaration_hash: Some("ee".repeat(32)),
            payer_declared_by_me: true,
            payer_history: Some(mostro_core::payer::PaymentHistory {
                payment_hash: "ee".repeat(32),
                buyer_mode: mostro_core::payer::BuyerMode::Reputation,
                successful_trades: 5,
                distinct_counterparties: 4,
                experienced_counterparties: 3,
                first_success_at: Some(1_699_000_000),
                last_success_at: Some(1_700_000_000),
            }),
            cashu_escrow_locked: Some(true),
            cashu_escrow_token: Some("cashuBescrow".to_string()),
            cashu_fee_token: Some("cashuBfee".to_string()),
            note: Some("my private note".to_string()),
            min_fiat: Some(50.0),
            max_fiat: Some(500.0),
            dispute_id: Some("dispute-uuid-1".to_string()),
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: Some(PayoutProofRecord {
                payment_request: "lnbc1payout".to_string(),
                preimage: "ff".repeat(32),
                amount: 299_100,
            }),
            privacy_mode: true,
            rated: true,
            my_rating: Some(5),
            fiat_was_sent: true,
            is_bond_invoice: Some(false),
            bond_slashed_at: Some(1_700_000_400),
            bond_payout_deadline: Some(1_701_296_400),
            cancel_initiator: Some(CancelInitiator::Peer),
            parent_order_id: Some("parent-uuid".to_string()),
            child_order_id: Some("child-uuid".to_string()),
            next_trade_pubkey: Some("12".repeat(32)),
            next_trade_index: Some(9),
            daemon_pubkey: "34".repeat(32),
            daemon_relays: vec!["wss://relay.mostro.network".to_string()],
            expires_at: Some(1_700_086_400),
            pending_rotation_pubkey: None,
            pending_rotation_index: None,
            cashu_mint_url: Some("https://mint.example.com".to_string()),
            cashu_pm_signatures: vec!["sig-a".to_string()],
            scruple_receive_address: Some("xsl1pexample".to_string()),
            scruple_txid: Some("56".repeat(32)),
            fixed_price_sats: Some(300_000),
            daemon_fee_rate: Some(0.006),
            pending_payout_invoice: Some("lnbc1pending".to_string()),
            add_invoice_drift_warning: Some("drift 18%".to_string()),
        };

        let make_sparse = |ts: i64| Trade {
            order_id: "rich-order-1".to_string(),
            d_tag: String::new(),
            maker_pubkey: String::new(),
            my_trade_pubkey: None,
            counterparty_pubkey: None,
            solver_pubkey: None,
            last_request_id: None,
            role: TradeRole::Taker,
            kind: String::new(),
            fiat_amount: String::new(),
            fiat_code: String::new(),
            sats_amount: None,
            buyer_net_sats: None,
            seller_total_sats: None,
            premium: 0.0,
            payment_methods: vec![],
            status: TradeStatus::Active,
            created_at: 0,
            updated_at: ts,
            trade_index: None,
            pending_hold_invoice: None,
            my_payout_invoice: None,
            needs_bond_invoice: false,
            needs_bond_payout: false,
            bond_payout_amount_sats: None,
            bond_payout_accepted: false,
            bond_payout_completed: false,
            terminal_at: None,
            counterparty_reputation: None,
            payer_declaration_hash: None,
            payer_declared_by_me: false,
            payer_history: None,
            cashu_escrow_locked: None,
            cashu_escrow_token: None,
            cashu_fee_token: None,
            note: None,
            min_fiat: None,
            max_fiat: None,
            dispute_id: None,
            payment_failed_attempts: None,
            payment_failed_retries_interval: None,
            payment_failed_reason: None,
            payout_proof: None,
            privacy_mode: false,
            rated: false,
            my_rating: None,
            fiat_was_sent: false,
            is_bond_invoice: None,
            bond_slashed_at: None,
            bond_payout_deadline: None,
            cancel_initiator: None,
            parent_order_id: None,
            child_order_id: None,
            next_trade_pubkey: None,
            next_trade_index: None,
            daemon_pubkey: String::new(),
            daemon_relays: vec![],
            expires_at: None,
            pending_rotation_pubkey: None,
            pending_rotation_index: None,
            cashu_mint_url: None,
            cashu_pm_signatures: vec![],
            scruple_receive_address: None,
            scruple_txid: None,
            fixed_price_sats: None,
            daemon_fee_rate: None,
            pending_payout_invoice: None,
            add_invoice_drift_warning: None,
        };

        // Test equal, older, and newer sparse remote timestamps.
        for (label, ts, expect_bond_accepted) in [
            ("equal_ts", full.updated_at, true),
            ("older_ts", full.updated_at - 50, true),
            // Strictly newer snapshot with `bond_payout_accepted = false` obeys
            // Phase 4.5 re-arm semantics while still preserving all other fields.
            ("newer_ts", full.updated_at + 50, false),
        ] {
            let sparse = make_sparse(ts);
            let merged = MostroPrefsBlob::merge_trades(
                std::slice::from_ref(&full),
                std::slice::from_ref(&sparse),
            );
            assert_eq!(merged.len(), 1, "{label}");
            let m = &merged[0];
            assert_eq!(m.d_tag, full.d_tag, "{label}");
            assert_eq!(m.maker_pubkey, full.maker_pubkey, "{label}");
            assert_eq!(m.my_trade_pubkey, full.my_trade_pubkey, "{label}");
            assert_eq!(m.counterparty_pubkey, full.counterparty_pubkey, "{label}");
            assert_eq!(m.solver_pubkey, full.solver_pubkey, "{label}");
            assert_eq!(m.last_request_id, full.last_request_id, "{label}");
            assert_eq!(m.kind, full.kind, "{label}");
            assert_eq!(m.fiat_amount, full.fiat_amount, "{label}");
            assert_eq!(m.fiat_code, full.fiat_code, "{label}");
            assert_eq!(m.sats_amount, full.sats_amount, "{label}");
            assert_eq!(m.buyer_net_sats, full.buyer_net_sats, "{label}");
            assert_eq!(m.seller_total_sats, full.seller_total_sats, "{label}");
            assert_eq!(m.premium, full.premium, "{label}");
            assert_eq!(m.payment_methods, full.payment_methods, "{label}");
            assert_eq!(m.status, TradeStatus::Dispute, "{label}: Dispute must not regress to Active");
            assert_eq!(m.created_at, full.created_at, "{label}");
            assert_eq!(m.trade_index, full.trade_index, "{label}");
            assert_eq!(m.pending_hold_invoice, full.pending_hold_invoice, "{label}");
            assert_eq!(m.my_payout_invoice, full.my_payout_invoice, "{label}");
            assert_eq!(m.needs_bond_invoice, full.needs_bond_invoice, "{label}");
            assert_eq!(m.needs_bond_payout, full.needs_bond_payout, "{label}");
            assert_eq!(m.bond_payout_amount_sats, full.bond_payout_amount_sats, "{label}");
            assert_eq!(m.bond_payout_accepted, expect_bond_accepted, "{label}");
            assert_eq!(m.counterparty_reputation, full.counterparty_reputation, "{label}");
            assert_eq!(m.payer_declaration_hash, full.payer_declaration_hash, "{label}");
            assert_eq!(m.payer_declared_by_me, full.payer_declared_by_me, "{label}");
            assert_eq!(m.payer_history, full.payer_history, "{label}");
            assert_eq!(m.cashu_escrow_locked, Some(true), "{label}");
            assert_eq!(m.cashu_escrow_token, full.cashu_escrow_token, "{label}");
            assert_eq!(m.cashu_fee_token, full.cashu_fee_token, "{label}");
            assert_eq!(m.note, full.note, "{label}");
            assert_eq!(m.min_fiat, full.min_fiat, "{label}");
            assert_eq!(m.max_fiat, full.max_fiat, "{label}");
            assert_eq!(m.dispute_id, full.dispute_id, "{label}");
            assert_eq!(m.payout_proof, full.payout_proof, "{label}");
            assert_eq!(m.privacy_mode, full.privacy_mode, "{label}");
            assert_eq!(m.rated, full.rated, "{label}");
            assert_eq!(m.my_rating, full.my_rating, "{label}");
            assert_eq!(m.fiat_was_sent, full.fiat_was_sent, "{label}");
            assert_eq!(m.is_bond_invoice, full.is_bond_invoice, "{label}");
            assert_eq!(m.bond_slashed_at, full.bond_slashed_at, "{label}");
            assert_eq!(m.bond_payout_deadline, full.bond_payout_deadline, "{label}");
            assert_eq!(m.cancel_initiator, full.cancel_initiator, "{label}");
            assert_eq!(m.parent_order_id, full.parent_order_id, "{label}");
            assert_eq!(m.child_order_id, full.child_order_id, "{label}");
            assert_eq!(m.next_trade_pubkey, full.next_trade_pubkey, "{label}");
            assert_eq!(m.next_trade_index, full.next_trade_index, "{label}");
            assert_eq!(m.daemon_pubkey, full.daemon_pubkey, "{label}");
            assert_eq!(m.daemon_relays, full.daemon_relays, "{label}");
            assert_eq!(m.expires_at, full.expires_at, "{label}");
            assert_eq!(m.cashu_mint_url, full.cashu_mint_url, "{label}");
            assert_eq!(m.cashu_pm_signatures, full.cashu_pm_signatures, "{label}");
            assert_eq!(m.scruple_receive_address, full.scruple_receive_address, "{label}");
            assert_eq!(m.scruple_txid, full.scruple_txid, "{label}");
            assert_eq!(m.fixed_price_sats, full.fixed_price_sats, "{label}");
            assert_eq!(m.daemon_fee_rate, full.daemon_fee_rate, "{label}");
            assert_eq!(m.pending_payout_invoice, full.pending_payout_invoice, "{label}");
            assert_eq!(
                m.add_invoice_drift_warning,
                full.add_invoice_drift_warning,
                "{label}"
            );
        }
    }

    #[test]
    fn merge_trades_recovery_atomic_pairs_bond_rearm_sigs_solver_and_pending_republish() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        use crate::stores::mostro::trade_store::{
            CancelInitiator, CounterpartyReputation, PayoutProofRecord,
        };

        // 1. Multi-device `PaymentFailed -> Settled` recovery (newer is Settled with cleared payment_failed_*).
        let mut pf = make_base_trade("pf-1", TradeRole::Taker, TradeStatus::PaymentFailed, 100);
        pf.payment_failed_attempts = Some(3);
        pf.payment_failed_retries_interval = Some(60);
        pf.payment_failed_reason = Some("no-route".to_string());
        pf.pending_payout_invoice = Some("lnbc1replacement".to_string());

        let mut recovered = pf.clone();
        recovered.status = TradeStatus::Settled;
        recovered.updated_at = 200;
        recovered.my_payout_invoice = Some("lnbc1replacement".to_string());
        recovered.pending_payout_invoice = None;
        recovered.payment_failed_attempts = None;
        recovered.payment_failed_retries_interval = None;
        recovered.payment_failed_reason = None;

        let merged_pf = MostroPrefsBlob::merge_trades(
            std::slice::from_ref(&pf),
            std::slice::from_ref(&recovered),
        );
        assert_eq!(merged_pf[0].status, TradeStatus::Settled);
        assert!(merged_pf[0].payment_failed_attempts.is_none());
        assert!(merged_pf[0].payment_failed_retries_interval.is_none());
        assert!(merged_pf[0].payment_failed_reason.is_none());
        assert!(merged_pf[0].pending_payout_invoice.is_none());
        assert_eq!(
            merged_pf[0].my_payout_invoice.as_deref(),
            Some("lnbc1replacement")
        );

        // If `payment_failed_reason` was NOT cleared on the Settled snapshot, stay in PaymentFailed.
        let mut uncleared = recovered.clone();
        uncleared.payment_failed_reason = Some("no-route".to_string());
        let merged_uncleared = MostroPrefsBlob::merge_trades(
            std::slice::from_ref(&pf),
            std::slice::from_ref(&uncleared),
        );
        assert_eq!(merged_uncleared[0].status, TradeStatus::PaymentFailed);

        // 2. Cashu Track B/D `Settled -> Dispute` allowed when cashu_mint_url is set, blocked otherwise.
        let mut cashu_settled = make_base_trade("cashu-d", TradeRole::Taker, TradeStatus::Settled, 100);
        cashu_settled.cashu_mint_url = Some("https://mint.example.com".to_string());
        let mut cashu_dispute = cashu_settled.clone();
        cashu_dispute.status = TradeStatus::Dispute;
        cashu_dispute.dispute_id = Some("disp-cashu".to_string());
        cashu_dispute.updated_at = 200;
        let merged_cashu_d = MostroPrefsBlob::merge_trades(&[cashu_settled], &[cashu_dispute]);
        assert_eq!(merged_cashu_d[0].status, TradeStatus::Dispute);
        assert_eq!(merged_cashu_d[0].dispute_id.as_deref(), Some("disp-cashu"));

        let ln_settled = make_base_trade("ln-d", TradeRole::Taker, TradeStatus::Settled, 100);
        let mut ln_dispute = ln_settled.clone();
        ln_dispute.status = TradeStatus::Dispute;
        ln_dispute.updated_at = 200;
        let merged_ln_d = MostroPrefsBlob::merge_trades(&[ln_settled], &[ln_dispute]);
        assert_eq!(merged_ln_d[0].status, TradeStatus::Settled);

        // 3. Atomic `(trade_index, my_trade_pubkey)` + synced `maker_pubkey` for Maker:
        //    higher non-zero trade_index wins even when older in updated_at.
        let mut maker_rot = make_base_trade("rot-atom", TradeRole::Maker, TradeStatus::Pending, 100);
        maker_rot.trade_index = Some(5);
        maker_rot.my_trade_pubkey = Some("55".repeat(32));
        maker_rot.maker_pubkey = "55".repeat(32);

        let mut maker_stale = make_base_trade("rot-atom", TradeRole::Maker, TradeStatus::Pending, 200);
        maker_stale.trade_index = Some(2);
        maker_stale.my_trade_pubkey = Some("22".repeat(32));
        maker_stale.maker_pubkey = "22".repeat(32);
        maker_stale.pending_rotation_pubkey = Some("55".repeat(32));
        maker_stale.pending_rotation_index = Some(5);

        let merged_rot = MostroPrefsBlob::merge_trades(&[maker_rot], &[maker_stale]);
        assert_eq!(merged_rot[0].trade_index, Some(5));
        assert_eq!(
            merged_rot[0].my_trade_pubkey.as_deref(),
            Some("55".repeat(32).as_str())
        );
        assert_eq!(merged_rot[0].maker_pubkey, "55".repeat(32));
        // Confirmed rotation (idx 5 >= pending 5) must clear stale pending_rotation_*.
        assert!(merged_rot[0].pending_rotation_pubkey.is_none());
        assert!(merged_rot[0].pending_rotation_index.is_none());

        // 4. Atomic `(pending_rotation_pubkey, pending_rotation_index)` cleared past PRETRADE_STATUSES.
        let mut pre_rot = make_base_trade("pre-rot", TradeRole::Maker, TradeStatus::Pending, 100);
        pre_rot.trade_index = Some(2);
        pre_rot.my_trade_pubkey = Some("22".repeat(32));
        pre_rot.pending_rotation_pubkey = Some("66".repeat(32));
        pre_rot.pending_rotation_index = Some(6);

        let mut taken = pre_rot.clone();
        taken.status = TradeStatus::WaitingBuyerInvoice;
        taken.updated_at = 200;
        let merged_taken = MostroPrefsBlob::merge_trades(&[pre_rot], &[taken]);
        assert_eq!(merged_taken[0].status, TradeStatus::WaitingBuyerInvoice);
        assert!(merged_taken[0].pending_rotation_pubkey.is_none());
        assert!(merged_taken[0].pending_rotation_index.is_none());

        // 5. Atomic `(next_trade_pubkey, next_trade_index)` stays paired without cross-side mixing.
        let mut next_a = make_base_trade("range-next", TradeRole::Maker, TradeStatus::Active, 100);
        next_a.next_trade_pubkey = Some("aa".repeat(32));
        next_a.next_trade_index = Some(10);
        let mut next_b = make_base_trade("range-next", TradeRole::Maker, TradeStatus::Active, 200);
        next_b.next_trade_pubkey = Some("bb".repeat(32));
        next_b.next_trade_index = Some(12);
        let merged_next = MostroPrefsBlob::merge_trades(&[next_a], &[next_b]);
        assert_eq!(
            merged_next[0].next_trade_pubkey.as_deref(),
            Some("bb".repeat(32).as_str())
        );
        assert_eq!(merged_next[0].next_trade_index, Some(12));

        // 6. Bond payout Phase 4.5 re-arm: `false` from newer overrides `true` (NEVER `|=`),
        //    while `bond_payout_completed` `|=` dominates when completed.
        let mut bond_accepted = make_base_trade("bond-1", TradeRole::Taker, TradeStatus::CanceledByAdmin, 100);
        bond_accepted.needs_bond_payout = true;
        bond_accepted.bond_payout_accepted = true;
        bond_accepted.bond_payout_completed = false;

        let mut bond_rearmed = bond_accepted.clone();
        bond_rearmed.bond_payout_accepted = false;
        bond_rearmed.updated_at = 200;
        let merged_rearm = MostroPrefsBlob::merge_trades(&[bond_accepted.clone()], &[bond_rearmed]);
        assert!(merged_rearm[0].needs_bond_payout);
        assert!(
            !merged_rearm[0].bond_payout_accepted,
            "Phase 4.5 re-arm (`false` from newer) must override `true`"
        );
        assert!(!merged_rearm[0].bond_payout_completed);

        let mut bond_done = bond_accepted.clone();
        bond_done.bond_payout_completed = true;
        bond_done.needs_bond_payout = false;
        bond_done.updated_at = 50; // even if older, completion dominates
        let merged_done = MostroPrefsBlob::merge_trades(&[bond_accepted], &[bond_done]);
        assert!(merged_done[0].bond_payout_completed);
        assert!(!merged_done[0].needs_bond_payout);
        assert!(merged_done[0].bond_payout_accepted);

        // 7. `cashu_escrow_locked` `Some(true)` dominates & `cashu_pm_signatures` union + dedup.
        let sig1 = serde_json::to_string(&mostro_core::prelude::CashuProofSignature::new(
            "sec1".to_string(),
            "sig1".to_string(),
        ))
        .unwrap();
        let sig1_alt_ws = r#"{ "secret": "sec1", "signature": "sig1" }"#.to_string();
        let sig2 = serde_json::to_string(&mostro_core::prelude::CashuProofSignature::new(
            "sec2".to_string(),
            "sig2".to_string(),
        ))
        .unwrap();

        let mut c_a = make_base_trade("cashu-sigs", TradeRole::Taker, TradeStatus::Active, 100);
        c_a.cashu_escrow_locked = Some(true);
        c_a.cashu_pm_signatures = vec![sig1.clone()];

        let mut c_b = make_base_trade("cashu-sigs", TradeRole::Taker, TradeStatus::Active, 200);
        c_b.cashu_escrow_locked = Some(false);
        c_b.cashu_pm_signatures = vec![sig1_alt_ws, sig2.clone()];

        let merged_c = MostroPrefsBlob::merge_trades(&[c_a], &[c_b]);
        assert_eq!(merged_c[0].cashu_escrow_locked, Some(true));
        assert_eq!(merged_c[0].cashu_pm_signatures.len(), 2);
        assert!(merged_c[0].cashu_pm_signatures.contains(&sig1));
        assert!(merged_c[0].cashu_pm_signatures.contains(&sig2));

        // 8. Mutable `solver_pubkey` = newer (allowing solver reassignment).
        let mut s_old = make_base_trade("disp-reassign", TradeRole::Taker, TradeStatus::Dispute, 100);
        s_old.dispute_id = Some("d-1".to_string());
        s_old.solver_pubkey = Some("11".repeat(32));
        let mut s_new = s_old.clone();
        s_new.solver_pubkey = Some("99".repeat(32));
        s_new.updated_at = 200;
        let merged_solver = MostroPrefsBlob::merge_trades(&[s_old], &[s_new]);
        assert_eq!(
            merged_solver[0].solver_pubkey.as_deref(),
            Some("99".repeat(32).as_str())
        );

        // 9. Maker-republished `Pending` clears stale transient taker/hold/payer fields
        //    while preserving maker identity, fund-safety receipts, and bond-payout claims.
        let mut waiting = make_base_trade(
            "repub-1",
            TradeRole::Maker,
            TradeStatus::WaitingBuyerInvoice,
            100,
        );
        waiting.trade_index = Some(4);
        waiting.my_trade_pubkey = Some("44".repeat(32));
        waiting.maker_pubkey = "44".repeat(32);
        waiting.counterparty_pubkey = Some("cc".repeat(32));
        waiting.counterparty_reputation = Some(CounterpartyReputation {
            rating: 4.5,
            reviews: 3,
            days: 10,
        });
        waiting.pending_hold_invoice = Some("lnbc1stale".to_string());
        waiting.my_payout_invoice = Some("lnbc1stalepayout".to_string());
        waiting.pending_payout_invoice = Some("lnbc1stalepending".to_string());
        waiting.add_invoice_drift_warning = Some("stale drift".to_string());
        waiting.is_bond_invoice = Some(true);
        waiting.needs_bond_invoice = true;
        waiting.buyer_net_sats = Some(99_000);
        waiting.seller_total_sats = Some(101_000);
        waiting.payer_declaration_hash = Some("ab".repeat(32));
        waiting.payer_declared_by_me = true;
        waiting.payer_history = Some(mostro_core::payer::PaymentHistory {
            payment_hash: "ab".repeat(32),
            buyer_mode: mostro_core::payer::BuyerMode::Reputation,
            successful_trades: 1,
            distinct_counterparties: 1,
            experienced_counterparties: 0,
            first_success_at: None,
            last_success_at: None,
        });
        waiting.fiat_was_sent = true;
        waiting.cancel_initiator = Some(CancelInitiator::Daemon);
        // Preserved fund-safety & maker bond-payout claim fields:
        waiting.cashu_mint_url = Some("https://mint.example.com".to_string());
        waiting.cashu_escrow_token = Some("cashuBkeep".to_string());
        waiting.cashu_fee_token = Some("cashuBfeekeep".to_string());
        waiting.payout_proof = Some(PayoutProofRecord {
            payment_request: "lnbc1proof".to_string(),
            preimage: "ef".repeat(32),
            amount: 50_000,
        });
        waiting.scruple_receive_address = Some("xsl1pkeep".to_string());
        waiting.scruple_txid = Some("78".repeat(32));
        waiting.needs_bond_payout = true;
        waiting.bond_payout_amount_sats = Some(2_000);
        waiting.bond_payout_deadline = Some(1_800_000_000);

        let mut republished = make_base_trade("repub-1", TradeRole::Maker, TradeStatus::Pending, 200);
        republished.trade_index = Some(4);
        republished.my_trade_pubkey = Some("44".repeat(32));
        republished.maker_pubkey = "44".repeat(32);

        let merged_repub = MostroPrefsBlob::merge_trades(&[waiting], &[republished]);
        let r = &merged_repub[0];
        assert_eq!(r.status, TradeStatus::Pending);
        // Transient taker/hold/payer fields MUST be cleared:
        assert!(r.counterparty_pubkey.is_none());
        assert!(r.counterparty_reputation.is_none());
        assert!(r.pending_hold_invoice.is_none());
        assert!(r.my_payout_invoice.is_none());
        assert!(r.pending_payout_invoice.is_none());
        assert!(r.add_invoice_drift_warning.is_none());
        assert!(r.is_bond_invoice.is_none());
        assert!(!r.needs_bond_invoice);
        assert!(r.buyer_net_sats.is_none());
        assert!(r.seller_total_sats.is_none());
        assert!(r.payer_declaration_hash.is_none());
        assert!(!r.payer_declared_by_me);
        assert!(r.payer_history.is_none());
        assert!(!r.fiat_was_sent);
        assert!(r.cancel_initiator.is_none());
        // Maker identity, fund-safety receipts, and bond-payout claim MUST survive:
        assert_eq!(r.trade_index, Some(4));
        assert_eq!(r.my_trade_pubkey.as_deref(), Some("44".repeat(32).as_str()));
        assert_eq!(r.maker_pubkey, "44".repeat(32));
        assert_eq!(r.cashu_mint_url.as_deref(), Some("https://mint.example.com"));
        assert_eq!(r.cashu_escrow_token.as_deref(), Some("cashuBkeep"));
        assert_eq!(r.cashu_fee_token.as_deref(), Some("cashuBfeekeep"));
        assert!(r.payout_proof.is_some());
        assert_eq!(r.scruple_receive_address.as_deref(), Some("xsl1pkeep"));
        assert_eq!(r.scruple_txid.as_deref(), Some("78".repeat(32).as_str()));
        assert!(r.needs_bond_payout);
        assert_eq!(r.bond_payout_amount_sats, Some(2_000));
        assert_eq!(r.bond_payout_deadline, Some(1_800_000_000));
    }
}
