//! [`MostroPrefsBlob`] — unified Mostro preferences encrypted to self via
//! the Mostro identity key (sync NIP-44).

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::stores::mostro::creation_ledger::CreationLedgerEntry;
use crate::stores::mostro::node_config::MostroNodeConfig;
use crate::stores::mostro::notification_store::MostroNotification;
use crate::stores::mostro::trade_store::Trade;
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

    /// Merge `remote` into `local` for trades: union by `order_id`,
    /// enforcing status monotonicity (`trade_store::apply_status`) so an older
    /// or lagging relay blob can never regress a newer local trade status.
    pub fn merge_trades(local: &[Trade], remote: &[Trade]) -> Vec<Trade> {
        use std::collections::HashMap;
        let mut by_order: HashMap<String, Trade> = HashMap::new();
        for t in local {
            by_order
                .entry(t.order_id.clone())
                .or_insert_with(|| t.clone());
        }
        for t in remote {
            let key = t.order_id.clone();
            match by_order.get(&key) {
                Some(existing) => {
                    if t.updated_at >= existing.updated_at {
                        let transition_allowed = crate::stores::mostro::trade_store::is_status_transition_allowed_for_trade(
                            existing.role,
                            &existing.kind,
                            &existing.status,
                            &t.status,
                        );
                        let mut merged = t.clone();
                        if !transition_allowed {
                            merged.status = existing.status;
                            if merged.terminal_at.is_none() {
                                merged.terminal_at = existing.terminal_at;
                            }
                        } else if merged.status.is_terminal() && merged.terminal_at.is_none() {
                            merged.terminal_at = existing.terminal_at;
                        }
                        merged.updated_at = existing.updated_at.max(t.updated_at);
                        if merged.my_trade_pubkey.is_none() && existing.my_trade_pubkey.is_some() {
                            merged.my_trade_pubkey = existing.my_trade_pubkey.clone();
                        }
                        if merged.cashu_escrow_token.is_none()
                            && existing.cashu_escrow_token.is_some()
                        {
                            merged.cashu_escrow_token = existing.cashu_escrow_token.clone();
                        }
                        if merged.cashu_fee_token.is_none() && existing.cashu_fee_token.is_some() {
                            merged.cashu_fee_token = existing.cashu_fee_token.clone();
                        }
                        if merged.cashu_mint_url.is_none() && existing.cashu_mint_url.is_some() {
                            merged.cashu_mint_url = existing.cashu_mint_url.clone();
                        }
                        if merged.cashu_pm_signatures.is_empty()
                            && !existing.cashu_pm_signatures.is_empty()
                        {
                            merged.cashu_pm_signatures = existing.cashu_pm_signatures.clone();
                        }
                        if merged.payout_proof.is_none() && existing.payout_proof.is_some() {
                            merged.payout_proof = existing.payout_proof.clone();
                        }
                        if merged.daemon_pubkey.is_empty() && !existing.daemon_pubkey.is_empty() {
                            merged.daemon_pubkey = existing.daemon_pubkey.clone();
                        }
                        if merged.daemon_relays.is_empty() && !existing.daemon_relays.is_empty() {
                            merged.daemon_relays = existing.daemon_relays.clone();
                        }
                        if merged.scruple_receive_address.is_none()
                            && existing.scruple_receive_address.is_some()
                        {
                            merged.scruple_receive_address =
                                existing.scruple_receive_address.clone();
                        }
                        if merged.scruple_txid.is_none() && existing.scruple_txid.is_some() {
                            merged.scruple_txid = existing.scruple_txid.clone();
                        }
                        if merged.my_rating.is_none() && existing.my_rating.is_some() {
                            merged.my_rating = existing.my_rating;
                        }
                        if merged.fixed_price_sats.is_none() && existing.fixed_price_sats.is_some()
                        {
                            merged.fixed_price_sats = existing.fixed_price_sats;
                        }
                        if merged.daemon_fee_rate.is_none() && existing.daemon_fee_rate.is_some() {
                            merged.daemon_fee_rate = existing.daemon_fee_rate;
                        }
                        merged.bond_payout_completed |= existing.bond_payout_completed;
                        by_order.insert(key, merged);
                    } else {
                        // Even when local is newer, pull forward any non-empty
                        // remote fund-safety fields or completed-bond markers.
                        let mut kept = existing.clone();
                        if kept.cashu_escrow_token.is_none() && t.cashu_escrow_token.is_some() {
                            kept.cashu_escrow_token = t.cashu_escrow_token.clone();
                        }
                        if kept.cashu_pm_signatures.is_empty() && !t.cashu_pm_signatures.is_empty()
                        {
                            kept.cashu_pm_signatures = t.cashu_pm_signatures.clone();
                        }
                        if kept.payout_proof.is_none() && t.payout_proof.is_some() {
                            kept.payout_proof = t.payout_proof.clone();
                        }
                        if kept.daemon_relays.is_empty() && !t.daemon_relays.is_empty() {
                            kept.daemon_relays = t.daemon_relays.clone();
                        }
                        if kept.fixed_price_sats.is_none() && t.fixed_price_sats.is_some() {
                            kept.fixed_price_sats = t.fixed_price_sats;
                        }
                        if kept.daemon_fee_rate.is_none() && t.daemon_fee_rate.is_some() {
                            kept.daemon_fee_rate = t.daemon_fee_rate;
                        }
                        kept.bond_payout_completed |= t.bond_payout_completed;
                        by_order.insert(key, kept);
                    }
                }
                None => {
                    by_order.insert(key, t.clone());
                }
            }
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
    /// local state (`local_epoch`) and a remote blob (`remote_epoch`).
    ///
    /// - `remote_epoch < local_epoch`: rejects the stale-epoch blob.
    /// - `remote_epoch > local_epoch`: discards ALL prior-epoch local trades &
    ///   ledger so prior-epoch history can never resurrect into the newer epoch.
    /// - `remote_epoch == local_epoch`: merges local and remote normally.
    pub(crate) fn reconcile_for_epoch(
        local_epoch: u32,
        local_trades: &[Trade],
        local_ledger: &[CreationLedgerEntry],
        remote_epoch: u32,
        remote_trades: &[Trade],
        remote_ledger: &[CreationLedgerEntry],
    ) -> EpochBlobMerge {
        if remote_epoch < local_epoch {
            return EpochBlobMerge::RejectedStale;
        }
        if remote_epoch > local_epoch {
            let mut trades = remote_trades.to_vec();
            trades.sort_compact_by_key(|b| std::cmp::Reverse(b.updated_at));
            let ledger = Self::merge_creation_ledger(&[], remote_ledger);
            return EpochBlobMerge::ReplacedForNewerEpoch { trades, ledger };
        }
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
        let settings = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.read().clone();
        let node_config =
            crate::stores::mostro::node_config::MOSTRO_NODE_CONFIG.read().clone();
        // Clone the whole store and let `bound_trades` sort + cap: taking the
        // first [`MAX_RECENT_TRADES`] entries in storage order (as before) can
        // drop the newest trades when the store is not sorted.
        let recent_trades = crate::stores::mostro::trade_store::TRADES.read().clone();
        let creation_ledger = crate::stores::mostro::creation_ledger::CREATION_LEDGER
            .read()
            .clone();
        let notifications = crate::stores::mostro::notification_store::NOTIFICATIONS
            .peek()
            .clone();
        let identity_epoch = crate::stores::mostro::keys::current_identity_epoch();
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
            node_config_cleared,
        };
        // Active, range-chain, and unpaid-bond trades are always retained;
        // remaining terminal trades cap at `MAX_RECENT_TRADES`.
        let _spillover = blob.bound_trades();
        blob
    }

    /// Apply the Mostro blob to existing per-store GlobalSignals.
    fn apply(&self, source: BlobSource) {
        use crate::stores::mostro::keys::EpochSyncOutcome;

        // Sync BIP-32 identity epoch before applying session caches.
        // Reject older-epoch blobs completely; when advancing to a newer epoch,
        // `apply_epoch_from_blob` wipes prior-epoch caches first so prior-epoch
        // trades/ledger/notifications can never resurrect into the new epoch.
        let epoch_outcome = crate::stores::mostro::keys::apply_epoch_from_blob(self.identity_epoch);
        if matches!(epoch_outcome, EpochSyncOutcome::RejectedStale { .. }) {
            log::debug!(
                "apply (mostro): ignored stale-epoch blob from {:?} (remote epoch={}, local epoch={})",
                source,
                self.identity_epoch,
                crate::stores::mostro::keys::current_identity_epoch(),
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

        // Never merge remote trades/ledger/notifications across mismatched epochs
        // if switching to the newer epoch failed (e.g. keys locked/uninitialized).
        if matches!(epoch_outcome, EpochSyncOutcome::Failed { .. }) {
            log::warn!(
                "apply (mostro): skipping session-data merge from {:?} after epoch sync failure (remote epoch={})",
                source,
                self.identity_epoch,
            );
            return;
        }

        let (local_epoch, remote_epoch) = match epoch_outcome {
            EpochSyncOutcome::Advanced { from, to } => (from, to),
            EpochSyncOutcome::Same => (self.identity_epoch, self.identity_epoch),
            EpochSyncOutcome::RejectedStale { .. } | EpochSyncOutcome::Failed { .. } => {
                unreachable!()
            }
        };

        let local_trades = if matches!(epoch_outcome, EpochSyncOutcome::Advanced { .. }) {
            Vec::new()
        } else {
            crate::stores::mostro::trade_store::TRADES.peek().clone()
        };
        let local_ledger = if matches!(epoch_outcome, EpochSyncOutcome::Advanced { .. }) {
            Vec::new()
        } else {
            crate::stores::mostro::creation_ledger::CREATION_LEDGER
                .peek()
                .clone()
        };

        match MostroPrefsBlob::reconcile_for_epoch(
            local_epoch,
            &local_trades,
            &local_ledger,
            remote_epoch,
            &self.recent_trades,
            &self.creation_ledger,
        ) {
            EpochBlobMerge::RejectedStale => return,
            EpochBlobMerge::ReplacedForNewerEpoch { trades, ledger } => {
                crate::stores::mostro::trade_store::replace_all_trades(trades);
                *crate::stores::mostro::creation_ledger::CREATION_LEDGER.write() = ledger;
            }
            EpochBlobMerge::MergedSameEpoch { trades, ledger } => {
                if !self.recent_trades.is_empty() {
                    crate::stores::mostro::trade_store::replace_all_trades(trades);
                }
                if !self.creation_ledger.is_empty() {
                    *crate::stores::mostro::creation_ledger::CREATION_LEDGER.write() = ledger;
                }
            }
        }

        // Notifications — on `Advanced`, prior-epoch notifications were wiped by
        // `apply_epoch_from_blob`, so `merge_from_blob` only populates the new epoch's.
        if !self.notifications.is_empty() {
            crate::stores::mostro::notification_store::merge_from_blob(self.notifications.clone());
        }

        log::debug!(
            "apply (mostro): applied from {:?} (epoch_outcome={:?}, {} trades, node_config={}, ledger={})",
            source,
            epoch_outcome,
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

        // Newer remote epoch (1 > 0) with empty remote trades/ledger must NOT
        // resurrect local epoch-0 trades or ledger entries.
        let adv_empty = MostroPrefsBlob::reconcile_for_epoch(
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
            1,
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

        // Newer remote epoch (1 > 0) with epoch-1 data replaces local epoch-0 data completely.
        let adv_non_empty = MostroPrefsBlob::reconcile_for_epoch(
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
            1,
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

        // Older remote epoch (0 < 1) must be rejected completely.
        let stale = MostroPrefsBlob::reconcile_for_epoch(
            1,
            std::slice::from_ref(&new_trade),
            std::slice::from_ref(&new_ledger),
            0,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
        );
        assert_eq!(stale, EpochBlobMerge::RejectedStale);

        // Same epoch (1 == 1) merges both trades and ledger as before.
        let same = MostroPrefsBlob::reconcile_for_epoch(
            1,
            std::slice::from_ref(&old_trade),
            std::slice::from_ref(&old_ledger),
            1,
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
}
