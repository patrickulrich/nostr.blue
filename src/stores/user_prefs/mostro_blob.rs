//! [`MostroPrefsBlob`] — unified Mostro preferences encrypted to self via
//! the Mostro identity key (sync NIP-44).

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::stores::mostro::creation_ledger::CreationLedgerEntry;
use crate::stores::mostro::node_config::MostroNodeConfig;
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
        }
    }
}

impl MostroPrefsBlob {
    /// Bound `recent_trades` to [`MAX_RECENT_TRADES`], returning any
    /// spillover (trades that should be archived). Also sorts the remaining
    /// trades by `updated_at` descending.
    pub fn bound_trades(&mut self) -> Vec<Trade> {
        self.recent_trades
            .sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        if self.recent_trades.len() <= MAX_RECENT_TRADES {
            return Vec::new();
        }
        self.recent_trades.split_off(MAX_RECENT_TRADES)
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
                        let transition_allowed = crate::stores::mostro::trade_store::is_status_transition_allowed_for_role(
                            existing.role,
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
                        if merged.scruple_receive_address.is_none()
                            && existing.scruple_receive_address.is_some()
                        {
                            merged.scruple_receive_address =
                                existing.scruple_receive_address.clone();
                        }
                        if merged.scruple_txid.is_none() && existing.scruple_txid.is_some() {
                            merged.scruple_txid = existing.scruple_txid.clone();
                        }
                        by_order.insert(key, merged);
                    }
                }
                None => {
                    by_order.insert(key, t.clone());
                }
            }
        }
        let mut merged: Vec<Trade> = by_order.into_values().collect();
        merged.sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        merged
    }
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

        let mut blob = MostroPrefsBlob {
            version: 1,
            settings,
            node_config,
            recent_trades,
            archive_cursor: carry_forward_archive_cursor(),
            creation_ledger,
        };
        // Newest-first, capped at the UI-visible `MAX_RECENT_TRADES`. The
        // spillover is not archived yet (nothing publishes the archive d-tag).
        let _spillover = blob.bound_trades();
        debug_assert!(blob.recent_trades.len() <= MAX_RECENT_TRADES);
        blob
    }

    /// Apply the Mostro blob to existing per-store GlobalSignals.
    fn apply(&self, source: BlobSource) {
        // Settings.
        let settings = self.settings.clone();
        let _ = crate::platform::storage::set_string(
            "nostr_blue_p2p_settings",
            &serde_json::to_string(&settings).unwrap_or_default(),
        );
        *crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.write() = settings;

        // Node config.
        if let Some(ref cfg) = self.node_config {
            *crate::stores::mostro::node_config::MOSTRO_NODE_CONFIG.write() = Some(cfg.clone());
        }

        // Trades — merge with any existing local trades.
        if !self.recent_trades.is_empty() {
            let local = crate::stores::mostro::trade_store::TRADES.read().clone();
            let merged = MostroPrefsBlob::merge_trades(&local, &self.recent_trades);
            *crate::stores::mostro::trade_store::TRADES.write() = merged;
        }

        // Creation ledger — merge remote entries into the local signal (union by
        // (trade_index, role) / (order_id, role), keeping the newer). This
        // restores the durable "orders I own" handle across devices.
        if !self.creation_ledger.is_empty() {
            let mut local =
                crate::stores::mostro::creation_ledger::CREATION_LEDGER.read().clone();
            for entry in &self.creation_ledger {
                let role = entry.role;
                let idx = entry.trade_index;
                if let Some(existing) = local.iter_mut().find(|e| {
                    let same_daemon = e.daemon_pubkey.is_empty()
                        || entry.daemon_pubkey.is_empty()
                        || e.daemon_pubkey.eq_ignore_ascii_case(&entry.daemon_pubkey);
                    same_daemon
                        && ((idx.is_some() && e.trade_index == idx && e.role == role)
                            || (e.order_id == entry.order_id && e.role == role))
                }) {
                    // Keep the confirmed/UUID'd version if either side has it.
                    if entry.confirmed && !existing.confirmed {
                        *existing = entry.clone();
                    }
                } else {
                    local.push(entry.clone());
                }
            }
            // Re-sort newest-first + bound (mirror append() invariants).
            local.sort_by_key(|e| std::cmp::Reverse(e.created_at));
            local.truncate(200);
            *crate::stores::mostro::creation_ledger::CREATION_LEDGER.write() = local;
        }

        log::debug!(
            "apply (mostro): applied from {:?} ({} trades, node_config={}, ledger={})",
            source,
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

    /// Strip sensitive P2P trade history, invoices, and creation ledger before
    /// writing the plaintext `platform::storage` cache; retain only UI settings,
    /// node config, and the archive cursor.
    fn sanitized_for_local_cache(&self) -> Self {
        Self {
            version: self.version,
            settings: self.settings.clone(),
            node_config: self.node_config.clone(),
            recent_trades: Vec::new(),
            archive_cursor: self.archive_cursor.clone(),
            creation_ledger: Vec::new(),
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
}
