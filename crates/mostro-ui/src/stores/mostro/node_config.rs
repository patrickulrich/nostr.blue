//! Mostro daemon node configuration
//!
//! Persists the user's selected Mostro daemon (pubkey + relay list) as a
//! NIP-78 app-data event on the user's write relays, with a fast local cache
//! in `platform::storage` for instant reads.
//!
//! NIP-78 (kind 30078) d-tag convention: `nostr.blue/p2p/node`
//!
//! This is the long-lived identity of the daemon the user trades with. The
//! flow builders in `flow.rs` always read the current node from here.
//!
//! The first time a user visits `/p2p` or takes a Mostro order, a default
//! configuration is seeded (currently a single mainnet daemon). Advanced
//! users can override it via `/settings/p2p` to point at a private node.

use dioxus::prelude::*;
use mostro_core::prelude::{Action, Transport};
use nostr::nips::nip09::EventDeletionRequest;
use nostr::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, IntoEventBuilder};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::result::Result;
use std::sync::{LazyLock, Mutex};

use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::publish_queue::types::QueueEventType;

/// NIP-78 d-tag for the node config event.
pub const NODE_CONFIG_D_TAG: &str = "nostr.blue/p2p/node";

/// Local cache key.
const CACHE_KEY: &str = "mostro_node_config";

/// Sentinel key set when the user explicitly clears their daemon.
/// Prevents `init_from_cache()` from re-seeding the default community node.
const CLEARED_SENTINEL_KEY: &str = "mostro_node_config_cleared";

/// Grace window (seconds) during which a newly rotated (`Action::TradePubkey`)
/// or range-child (`Payload::NextTrade`) trade pubkey mines `pow_first_contact`.
///
/// Upstream `mostro`'s `SpamGate` only calls `add_known()` immediately for
/// `NewOrder`/`TakeBuy`/`TakeSell`/`AdminTakeDispute`; keys introduced by
/// `TradePubkey` rotation or `NextTrade` child creation enter the known-keys
/// cache on the next periodic DB refresh (~60s). A 90s grace window covers the
/// 60s refresh interval plus clock/relay skew so follow-up actions are never
/// silently dropped by `SpamGate`.
pub const SPAM_GATE_FIRST_CONTACT_GRACE_SECS: u64 = 90;

static RECENT_UNRECOGNIZED_TRADE_PUBKEYS: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Record a newly introduced trade pubkey (from `Action::TradePubkey` rotation
/// or range-child `NextTrade` spawn) so follow-up actions sent from it within
/// [`SPAM_GATE_FIRST_CONTACT_GRACE_SECS`] clear `pow_first_contact`.
pub fn mark_trade_pubkey_needs_first_contact_pow(trade_pubkey_hex: &str) {
    mark_trade_pubkey_needs_first_contact_pow_at(
        trade_pubkey_hex,
        crate::platform::timestamp::now_secs(),
    );
}

pub fn mark_trade_pubkey_needs_first_contact_pow_at(trade_pubkey_hex: &str, now_secs: u64) {
    let key = trade_pubkey_hex.trim().to_ascii_lowercase();
    if key.is_empty() {
        return;
    }
    let expires_at = now_secs.saturating_add(SPAM_GATE_FIRST_CONTACT_GRACE_SECS);
    let mut map = RECENT_UNRECOGNIZED_TRADE_PUBKEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, &mut exp| exp > now_secs);
    map.entry(key)
        .and_modify(|cur| *cur = (*cur).max(expires_at))
        .or_insert(expires_at);
}

/// Returns `true` if `trade_pubkey_hex` is still inside its post-rotation /
/// post-`NextTrade` first-contact `SpamGate` grace window.
pub fn trade_pubkey_needs_first_contact_pow(trade_pubkey_hex: &str) -> bool {
    trade_pubkey_needs_first_contact_pow_at(
        trade_pubkey_hex,
        crate::platform::timestamp::now_secs(),
    )
}

pub fn trade_pubkey_needs_first_contact_pow_at(trade_pubkey_hex: &str, now_secs: u64) -> bool {
    let key = trade_pubkey_hex.trim().to_ascii_lowercase();
    if key.is_empty() {
        return false;
    }
    let mut map = RECENT_UNRECOGNIZED_TRADE_PUBKEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, &mut exp| exp > now_secs);
    map.get(&key).is_some_and(|&exp| now_secs < exp)
}

pub fn clear_first_contact_trade_pubkeys() {
    RECENT_UNRECOGNIZED_TRADE_PUBKEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Bumped only if the on-wire `MostroNodeConfig` schema changes.
pub const NODE_CONFIG_VERSION: u32 = 2;


/// Persisted representation of the user's Mostro node selection.
///
/// Phase 6.2 (M14): extended with bond/fee/min-max/fiat fields so they
/// survive across restarts. Previously only `pow` and
/// `bond_payout_claim_window_days` were persisted; all other fields lived
/// only in the in-memory `MOSTRO_NODE_INFO` signal and were lost on logout
/// or restart.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MostroNodeConfig {
    /// Bumped when the schema changes; older records are ignored.
    pub version: u32,
    /// Daemon pubkey (hex or npub). Will be normalized to hex on save.
    pub pubkey: String,
    /// Relay URLs the daemon can be reached at. Must be non-empty.
    pub relays: Vec<String>,
    /// Free-form label for the user to recognize the node in UI.
    pub label: Option<String>,
    /// Unix timestamp (seconds) of the last update.
    pub updated_at: u64,
    /// Proof-of-Work required by the daemon (from kind 38385 `pow` tag).
    #[serde(default)]
    pub pow: u8,
    /// Bond payout claim window in days (from kind 38385). Default: 30.
    #[serde(default = "default_bond_claim_window")]
    pub bond_payout_claim_window_days: u32,
    // Phase 6.2 (M14): all fields below are persisted from kind 38385 info
    // events so they survive restarts. They were previously only in-memory.
    #[serde(default)]
    pub fee: Option<f64>,
    #[serde(default)]
    pub min_order_amount: Option<u64>,
    #[serde(default)]
    pub max_order_amount: Option<u64>,
    #[serde(default)]
    pub expiration_seconds: Option<u64>,
    #[serde(default)]
    pub fiat_currencies_accepted: Vec<String>,
    #[serde(default)]
    pub hold_invoice_expiration_window: Option<u64>,
    #[serde(default)]
    pub hold_invoice_cltv_delta: Option<u64>,
    #[serde(default)]
    pub invoice_expiration_window: Option<u64>,
    #[serde(default)]
    pub bond_enabled: bool,
    #[serde(default)]
    pub bond_amount_pct: Option<f64>,
    #[serde(default)]
    pub bond_base_amount_sats: Option<u64>,
    #[serde(default)]
    pub bond_apply_to: Option<String>,
    #[serde(default)]
    pub bond_slash_on_waiting_timeout: Option<bool>,
    #[serde(default)]
    pub bond_slash_node_share_pct: Option<f64>,
    /// Mostro protocol version advertised by the daemon in its kind-38385
    /// `protocol_version` tag (`1` = legacy NIP-59 gift-wrap, `2` = NIP-44 direct).
    /// Defaults to `2` for `mostro-core 0.18+`.
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u8,
    /// Stiffer PoW difficulty the daemon requires for first-contact messages
    /// outside the active-trade cache (`pow_first_contact` kind-38385 tag).
    #[serde(default)]
    pub pow_first_contact: Option<u8>,
    /// Daemon `maintenance_mode` flag (when true, new orders & takes are paused).
    #[serde(default)]
    pub maintenance_mode: bool,
    /// Escrow mode advertised by daemon (`"lightning"` or `"cashu"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escrow_mode: Option<String>,
    /// Primary Cashu mint URL (legacy single-value alias; kept synced with `cashu_mint_urls[0]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_mint_url: Option<String>,
    /// All accepted Cashu mint URLs advertised via multi-value `cashu_mint_url` tag.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cashu_mint_urls: Vec<String>,
    /// Cashu escrow seller-recovery locktime floor in days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_escrow_locktime_days: Option<u64>,
    /// Escrow hold-invoice deadline safety margin in Bitcoin blocks (`escrow_deadline_margin_blocks`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escrow_deadline_margin_blocks: Option<u64>,
    /// Whether the daemon has anti-triangulation payer history enabled (`payer_history_enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer_history_enabled: Option<bool>,
    /// Whether the daemon requires buyers to declare payer details before `FiatSent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer_declaration_required: Option<bool>,
    /// Minimum trades threshold for "Established" payer history tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer_history_experienced_min_trades: Option<u32>,
    /// Minimum account age (days) threshold for "Established" payer history tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer_history_experienced_min_days: Option<u32>,
    /// Portable reputation issuer pubkey advertised when export is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reputation_issuer: Option<String>,
    /// True when the daemon advertises the `reputation_import_issuers` tag (even if empty).
    #[serde(default)]
    pub reputation_import_enabled: bool,
    /// Trusted external reputation issuer pubkeys accepted for import.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reputation_import_issuers: Vec<String>,
    /// Order expiration window in hours (from kind 38385 `expiration_hours`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiration_hours: Option<u64>,
    /// Max orders returned per `Action::Orders` batch (default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_orders_per_response: Option<u64>,
    /// Serbero automated dispute assistant pubkey (if enabled on the daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serbero: Option<String>,
    /// Lightning networks supported by the daemon's LND node (`mainnet`, `signet`, etc.).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lnd_networks: Vec<String>,
    /// Daemon software version string from kind-38385 `mostro_version` tag (e.g. `"0.20.5"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mostro_version: Option<String>,
    /// Timestamp (`created_at`) of the last applied kind-38385 info event.
    #[serde(default)]
    pub info_updated_at: u64,
    /// Timestamp (`created_at`) of the last applied kind-10002 NIP-65 relay event.
    #[serde(default)]
    pub nip65_updated_at: u64,
}

fn default_bond_claim_window() -> u32 {
    // Matches `mostrod v0.20.5` default `bond_payout_claim_window_days = 15`.
    15
}

fn default_protocol_version() -> u8 {
    2
}

/// Parsed daemon capabilities from a kind 38385 info event.
///
/// Phase 6.1 (M13): added `bond_apply_to`, `bond_slash_on_waiting_timeout`,
/// `bond_slash_node_share_pct`, `lnd_uris` (daemon-published tag name),
/// the non-spec `lnd_node_alias`/`lnd_node_pubkey` which are kept for
/// backward compat).
#[derive(Clone, Debug)]
pub struct MostroNodeInfo {
    pub mostro_version: Option<String>,
    pub max_order_amount: Option<u64>,
    pub min_order_amount: Option<u64>,
    pub expiration_hours: Option<u64>,
    pub expiration_seconds: Option<u64>,
    pub fiat_currencies_accepted: Vec<String>,
    pub max_orders_per_response: Option<u64>,
    pub fee: Option<f64>,
    pub pow: u8,
    pub bond_enabled: bool,
    pub bond_amount_pct: Option<f64>,
    pub bond_base_amount_sats: Option<u64>,
    /// `"take"`, `"make"`, or `"both"`. Controls when the daemon requires anti-abuse bonds.
    pub bond_apply_to: Option<String>,
    /// Whether the daemon slashes bonds on waiting-state timeout.
    pub bond_slash_on_waiting_timeout: Option<bool>,
    /// Fraction of a slashed bond that the node keeps (vs. the winning counterparty).
    pub bond_slash_node_share_pct: Option<f64>,
    pub bond_payout_claim_window_days: u32,
    pub hold_invoice_expiration_window: Option<u64>,
    pub hold_invoice_cltv_delta: Option<u64>,
    pub invoice_expiration_window: Option<u64>,
    /// Mostro protocol version (`protocol_version` kind-38385 tag). `1` = legacy gift-wrap, `2` = NIP-44 direct.
    pub protocol_version: u8,
    /// Stiffer PoW required for first-contact v2 messages (`pow_first_contact` tag).
    pub pow_first_contact: Option<u8>,
    /// Spec-conformant LND node URI (comma-joined pubkeys or URIs).
    pub lnd_uris: Option<String>,
    /// Legacy non-spec field kept for backward compat with older daemons.
    pub lnd_node_alias: Option<String>,
    /// Legacy non-spec field kept for backward compat with older daemons.
    pub lnd_node_pubkey: Option<String>,
    /// Push notification server URL (`push_server_url` tag).
    pub push_server_url: Option<String>,
    /// `mostro 0.20.5`: maintenance mode (draining escrow; no new orders or takes).
    pub maintenance_mode: bool,
    /// `mostro 0.20.5`: `"lightning"` or `"cashu"`.
    pub escrow_mode: Option<String>,
    /// `mostro 0.20.5`: first accepted Cashu mint URL (alias for `cashu_mint_urls.first()`).
    pub cashu_mint_url: Option<String>,
    /// `mostro 0.20.5`: all accepted Cashu mint URLs from multi-value `cashu_mint_url` tag.
    pub cashu_mint_urls: Vec<String>,
    /// `mostro 0.20.5`: Cashu escrow locktime in days.
    pub cashu_escrow_locktime_days: Option<u64>,
    /// `mostro 0.20.5`: escrow deadline safety margin in blocks.
    pub escrow_deadline_margin_blocks: Option<u64>,
    /// `mostro 0.20.5`: whether payer history tracking is enabled on this daemon.
    pub payer_history_enabled: Option<bool>,
    /// `mostro 0.20.5`: whether buyer payer declaration is required before `FiatSent`.
    pub payer_declaration_required: Option<bool>,
    /// `mostro 0.20.5`: min trades threshold for established payer tier.
    pub payer_history_experienced_min_trades: Option<u32>,
    /// `mostro 0.20.5`: min age (days) threshold for established payer tier.
    pub payer_history_experienced_min_days: Option<u32>,
    /// `mostro 0.20.5`: Serbero automated dispute assistant pubkey.
    pub serbero: Option<String>,
    /// `mostro 0.20.5`: portable reputation issuer pubkey.
    pub reputation_issuer: Option<String>,
    /// `mostro 0.20.5`: true whenever `reputation_import_issuers` tag is advertised.
    pub reputation_import_enabled: bool,
    /// `mostro 0.20.5`: trusted external reputation issuer pubkeys.
    pub reputation_import_issuers: Vec<String>,
    /// `mostro 0.20.5`: LND daemon version string.
    pub lnd_version: Option<String>,
    /// `mostro 0.20.5`: LND commit hash.
    pub lnd_commit_hash: Option<String>,
    /// `mostro 0.20.5`: LND chains (e.g. `bitcoin`).
    pub lnd_chains: Vec<String>,
    /// `mostro 0.20.5`: LND networks (e.g. `mainnet`, `signet`, `testnet`, `regtest`).
    pub lnd_networks: Vec<String>,
    /// `mostro 0.20.5`: optional instance name from `y[2]`.
    pub instance_name: Option<String>,
}

impl Default for MostroNodeInfo {
    fn default() -> Self {
        Self {
            mostro_version: None,
            max_order_amount: None,
            min_order_amount: None,
            expiration_hours: None,
            expiration_seconds: None,
            fiat_currencies_accepted: Vec::new(),
            max_orders_per_response: None,
            fee: None,
            pow: 0,
            bond_enabled: false,
            bond_amount_pct: None,
            bond_base_amount_sats: None,
            bond_apply_to: None,
            bond_slash_on_waiting_timeout: None,
            bond_slash_node_share_pct: None,
            bond_payout_claim_window_days: default_bond_claim_window(),
            hold_invoice_expiration_window: None,
            hold_invoice_cltv_delta: None,
            invoice_expiration_window: None,
            protocol_version: default_protocol_version(),
            pow_first_contact: None,
            lnd_uris: None,
            lnd_node_alias: None,
            lnd_node_pubkey: None,
            push_server_url: None,
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            serbero: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            lnd_version: None,
            lnd_commit_hash: None,
            lnd_chains: Vec::new(),
            lnd_networks: Vec::new(),
            instance_name: None,
        }
    }
}

/// Extract all non-empty string values from a potentially multi-element Nostr tag
/// (`["tag", v1, v2, ...]`), also splitting any comma-separated elements for backward compat.
fn parse_multi_value_tag(tag: &Tag) -> Vec<String> {
    let slice = tag.as_slice();
    if slice.len() <= 1 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in &slice[1..] {
        for part in item.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

/// Returns `true` when `mostro_version` is missing or strictly below `0.21.0`
/// (used to display the non-dismissible experimental Cashu advisory on `mostrod < 0.21.0`).
pub fn is_mostro_version_below_0_21(version: Option<&str>) -> bool {
    let Some(raw) = version.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let clean = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')).unwrap_or(raw);
    let core = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major: u32 = match parts.next().and_then(|s| s.parse().ok()) {
        Some(v) => v,
        None => return true,
    };
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor) < (0, 21)
}

/// Human-readable incompatibility explanation when `protocol_version != 2`.
pub fn unsupported_protocol_reason_for(protocol_version: u8) -> Option<String> {
    match protocol_version {
        2 => None,
        1 => Some(
            "This daemon advertises legacy protocol v1 (NIP-59), which was removed in protocol v2. Switch to a protocol v2 daemon."
                .to_string(),
        ),
        0 => Some(
            "This daemon advertised an invalid or unrecognized protocol_version tag. Switch to a verified protocol v2 daemon."
                .to_string(),
        ),
        v => Some(format!(
            "This daemon requires newer protocol v{v}, which is not yet supported by this app version. Please update nostr.blue."
        )),
    }
}

impl MostroNodeInfo {
    /// True if this daemon advertises legacy protocol v1 (incompatible with protocol v2).
    pub fn is_legacy_v1(&self) -> bool {
        self.protocol_version == 1
    }

    /// True if this daemon's protocol version is not supported (`!= 2`).
    pub fn is_unsupported_protocol(&self) -> bool {
        self.protocol_version != 2
    }

    /// Human-readable reason if this daemon's protocol version is unsupported (`!= 2`).
    pub fn unsupported_protocol_reason(&self) -> Option<String> {
        unsupported_protocol_reason_for(self.protocol_version)
    }

    /// True when this Cashu-mode daemon runs `mostrod < 0.21.0` (experimental escrow warning).
    pub fn is_cashu_experimental(&self) -> bool {
        self.escrow_mode
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("cashu"))
            && is_mostro_version_below_0_21(self.mostro_version.as_deref())
    }

    pub fn from_event(event: &NostrEvent) -> Option<Self> {
        if event.kind.as_u16() != 38385 {
            return None;
        }
        // MOSTRO-075: authenticate event signature and ensure the parameterized
        // replaceable `d` tag matches the signing daemon pubkey.
        if event.verify().is_err() {
            log::debug!("Rejecting kind-38385 event {}: invalid signature", event.id);
            return None;
        }
        let author_hex = event.pubkey.to_hex();
        let d_tag = event.tags.identifier();
        if d_tag.as_deref() != Some(author_hex.as_str()) {
            log::debug!(
                "Rejecting kind-38385 event {}: d-tag {:?} != author {}",
                event.id,
                d_tag,
                author_hex
            );
            return None;
        }
        // Validate required platform tags: `y[1] == "mostro"` and `z[1] == "info"`.
        let has_y = event.tags.iter().any(|t| {
            t.kind() == "y"
                && t.as_slice().get(1).map(|s| s.as_str()) == Some("mostro")
        });
        let has_z = event.tags.iter().any(|t| {
            t.kind() == "z"
                && t.as_slice().get(1).map(|s| s.as_str()) == Some("info")
        });
        if !has_y || !has_z {
            log::debug!(
                "Rejecting kind-38385 event: missing y=mostro ({}) or z=info ({})",
                has_y, has_z
            );
            return None;
        }

        let mut info = MostroNodeInfo {
            // Per the Mostro NIP-69/v2 spec, a kind-38385 info event that omits the
            // `protocol_version` tag is a legacy v1 daemon (`1`), never silently `2`.
            protocol_version: 1,
            ..Default::default()
        };
        if let Some(y_tag) = event.tags.iter().find(|t| t.kind() == "y") {
            info.instance_name = y_tag
                .as_slice()
                .get(2)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        for tag in event.tags.iter() {
            let kind = tag.kind();
            // Multi-value tags (which may legitimately have 0 values, e.g.
            // `["reputation_import_issuers"]` when import is enabled with an
            // empty trust list) MUST be inspected before the `tag.content()` check.
            if kind == "reputation_import_issuers" {
                info.reputation_import_enabled = true;
                let keys = parse_multi_value_tag(tag);
                for k in keys {
                    if !info.reputation_import_issuers.iter().any(|e| e == &k) {
                        info.reputation_import_issuers.push(k);
                    }
                }
                continue;
            } else if kind == "cashu_mint_url" {
                let urls = parse_multi_value_tag(tag);
                for u in urls {
                    match nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&u) {
                        Ok(canon) => {
                            if !info.cashu_mint_urls.iter().any(|e| e == &canon) {
                                info.cashu_mint_urls.push(canon);
                            }
                        }
                        Err(reason) => {
                            log::debug!(
                                "Ignoring untrusted kind-38385 cashu_mint_url '{u}': {reason}"
                            );
                        }
                    }
                }
                info.cashu_mint_url = info.cashu_mint_urls.first().cloned();
                continue;
            }

            let val = match tag.content() {
                Some(v) => v.to_string(),
                None => continue,
            };
            if kind == "mostro_version" {
                info.mostro_version = Some(val);
            } else if kind == "max_order_amount" {
                info.max_order_amount = val.parse().ok();
            } else if kind == "min_order_amount" {
                info.min_order_amount = val.parse().ok();
            } else if kind == "expiration_hours" {
                info.expiration_hours = val.parse().ok();
            } else if kind == "expiration_seconds" {
                info.expiration_seconds = val.parse().ok();
            } else if kind == "fiat_currencies_accepted" {
                info.fiat_currencies_accepted = parse_multi_value_tag(tag);
            } else if kind == "max_orders_per_response" {
                info.max_orders_per_response = val.parse().ok();
            } else if kind == "fee" {
                info.fee = val.parse().ok();
            } else if kind == "pow" {
                info.pow = val.parse().unwrap_or(0);
            } else if kind == "protocol_version" {
                // Unparseable values yield `0` (unsupported/invalid) rather than
                // silently assuming `2`.
                info.protocol_version = val.trim().parse::<u8>().unwrap_or(0);
            } else if kind == "pow_first_contact" {
                info.pow_first_contact = val.parse::<u8>().ok();
            } else if kind == "bond_enabled" {
                info.bond_enabled = matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                );
            } else if kind == "bond_amount_pct" {
                info.bond_amount_pct = val.parse().ok();
            } else if kind == "bond_base_amount_sats" {
                info.bond_base_amount_sats = val.parse().ok();
            } else if kind == "bond_payout_claim_window_days" {
                if let Ok(days) = val.parse::<u32>()
                    && days > 0
                {
                    info.bond_payout_claim_window_days = days;
                }
            } else if kind == "bond_apply_to" {
                info.bond_apply_to = Some(val);
            } else if kind == "bond_slash_on_waiting_timeout" {
                info.bond_slash_on_waiting_timeout = Some(matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                ));
            } else if kind == "bond_slash_node_share_pct" {
                info.bond_slash_node_share_pct = val.parse().ok();
            } else if kind == "hold_invoice_expiration_window" {
                info.hold_invoice_expiration_window = val.parse().ok();
            } else if kind == "hold_invoice_cltv_delta" {
                info.hold_invoice_cltv_delta = val.parse().ok();
            } else if kind == "invoice_expiration_window" {
                info.invoice_expiration_window = val.parse().ok();
            } else if kind == "lnd_uris" || kind == "lnd_node_uri" {
                info.lnd_uris = Some(val);
            } else if kind == "lnd_node_alias" {
                info.lnd_node_alias = Some(val);
            } else if kind == "lnd_node_pubkey" {
                info.lnd_node_pubkey = Some(val);
            } else if kind == "push_server_url" {
                info.push_server_url = Some(val);
            } else if kind == "maintenance_mode" {
                info.maintenance_mode = matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                );
            } else if kind == "escrow_mode" {
                info.escrow_mode = Some(val);
            } else if kind == "cashu_escrow_locktime_days" {
                info.cashu_escrow_locktime_days = val.parse().ok();
            } else if kind == "escrow_deadline_margin_blocks" {
                info.escrow_deadline_margin_blocks = val.parse().ok();
            } else if kind == "payer_history_enabled" {
                info.payer_history_enabled = Some(matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                ));
            } else if kind == "payer_declaration_required" {
                info.payer_declaration_required = Some(matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                ));
            } else if kind == "payer_history_experienced_min_trades" {
                info.payer_history_experienced_min_trades = val.parse().ok();
            } else if kind == "payer_history_experienced_min_days" {
                info.payer_history_experienced_min_days = val.parse().ok();
            } else if kind == "serbero" {
                info.serbero = Some(val);
            } else if kind == "reputation_issuer" {
                info.reputation_issuer = Some(val);
            } else if kind == "lnd_version" {
                info.lnd_version = Some(val);
            } else if kind == "lnd_commit_hash" {
                info.lnd_commit_hash = Some(val);
            } else if kind == "lnd_chains" {
                info.lnd_chains = parse_multi_value_tag(tag);
            } else if kind == "lnd_networks" {
                info.lnd_networks = parse_multi_value_tag(tag);
            }
        }
        Some(info)
    }
}

impl MostroNodeConfig {
    /// Construct a new config. Returns an error if `relays` is empty.
    #[allow(clippy::too_many_arguments)]
    pub fn new(pubkey: String, relays: Vec<String>, label: Option<String>) -> Result<Self, String> {
        if relays.is_empty() {
            return Err("node config must include at least one relay".to_string());
        }
        let normalized_pk = super::helpers::parse_node_pubkey(pubkey.trim())
            .map(|pk| pk.to_hex())
            .map_err(|e| format!("Invalid daemon pubkey: {e}"))?;
        Ok(Self {
            version: NODE_CONFIG_VERSION,
            pubkey: normalized_pk,
            relays,
            label,
            updated_at: crate::platform::timestamp::now_secs(),
            pow: 0,
            bond_payout_claim_window_days: default_bond_claim_window(),
            fee: None,
            min_order_amount: None,
            max_order_amount: None,
            expiration_seconds: None,
            fiat_currencies_accepted: Vec::new(),
            hold_invoice_expiration_window: None,
            hold_invoice_cltv_delta: None,
            invoice_expiration_window: None,
            bond_enabled: false,
            bond_amount_pct: None,
            bond_base_amount_sats: None,
            bond_apply_to: None,
            bond_slash_on_waiting_timeout: None,
            bond_slash_node_share_pct: None,
            protocol_version: 2,
            pow_first_contact: None,
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            expiration_hours: None,
            max_orders_per_response: None,
            serbero: None,
            lnd_networks: Vec::new(),
            mostro_version: None,
            info_updated_at: 0,
            nip65_updated_at: 0,
        })
    }

    pub fn apply_info(&mut self, info: &MostroNodeInfo) {
        self.mostro_version = info.mostro_version.clone();
        self.pow = info.pow;
        if info.bond_payout_claim_window_days > 0 {
            self.bond_payout_claim_window_days = info.bond_payout_claim_window_days;
        }
        self.fee = info.fee;
        self.min_order_amount = info.min_order_amount;
        self.max_order_amount = info.max_order_amount;
        self.expiration_seconds = info.expiration_seconds;
        self.expiration_hours = info.expiration_hours;
        self.max_orders_per_response = info.max_orders_per_response;
        self.fiat_currencies_accepted = info.fiat_currencies_accepted.clone();
        self.hold_invoice_expiration_window = info.hold_invoice_expiration_window;
        self.hold_invoice_cltv_delta = info.hold_invoice_cltv_delta;
        self.invoice_expiration_window = info.invoice_expiration_window;
        self.bond_enabled = info.bond_enabled;
        self.bond_amount_pct = info.bond_amount_pct;
        self.bond_base_amount_sats = info.bond_base_amount_sats;
        self.bond_apply_to = info.bond_apply_to.clone();
        self.bond_slash_on_waiting_timeout = info.bond_slash_on_waiting_timeout;
        self.bond_slash_node_share_pct = info.bond_slash_node_share_pct;
        self.protocol_version = info.protocol_version;
        self.pow_first_contact = info.pow_first_contact;
        self.maintenance_mode = info.maintenance_mode;
        self.escrow_mode = info.escrow_mode.clone();
        self.cashu_mint_urls = info.cashu_mint_urls.clone();
        self.cashu_mint_url = info
            .cashu_mint_urls
            .first()
            .cloned()
            .or_else(|| info.cashu_mint_url.clone());
        self.cashu_escrow_locktime_days = info.cashu_escrow_locktime_days;
        self.escrow_deadline_margin_blocks = info.escrow_deadline_margin_blocks;
        self.payer_history_enabled = info.payer_history_enabled;
        self.payer_declaration_required = info.payer_declaration_required;
        self.payer_history_experienced_min_trades = info.payer_history_experienced_min_trades;
        self.payer_history_experienced_min_days = info.payer_history_experienced_min_days;
        self.reputation_issuer = info.reputation_issuer.clone();
        self.reputation_import_enabled = info.reputation_import_enabled;
        self.reputation_import_issuers = info.reputation_import_issuers.clone();
        self.serbero = info.serbero.clone();
        self.lnd_networks = info.lnd_networks.clone();
    }

    /// Preserve cached kind-38385 capabilities when editing relays/label for the
    /// *same* daemon pubkey in Settings.
    pub fn copy_capabilities_from(&mut self, prev: &MostroNodeConfig) {
        self.pow = prev.pow;
        self.bond_payout_claim_window_days = prev.bond_payout_claim_window_days;
        self.fee = prev.fee;
        self.min_order_amount = prev.min_order_amount;
        self.max_order_amount = prev.max_order_amount;
        self.expiration_seconds = prev.expiration_seconds;
        self.expiration_hours = prev.expiration_hours;
        self.max_orders_per_response = prev.max_orders_per_response;
        self.fiat_currencies_accepted = prev.fiat_currencies_accepted.clone();
        self.hold_invoice_expiration_window = prev.hold_invoice_expiration_window;
        self.hold_invoice_cltv_delta = prev.hold_invoice_cltv_delta;
        self.invoice_expiration_window = prev.invoice_expiration_window;
        self.bond_enabled = prev.bond_enabled;
        self.bond_amount_pct = prev.bond_amount_pct;
        self.bond_base_amount_sats = prev.bond_base_amount_sats;
        self.bond_apply_to = prev.bond_apply_to.clone();
        self.bond_slash_on_waiting_timeout = prev.bond_slash_on_waiting_timeout;
        self.bond_slash_node_share_pct = prev.bond_slash_node_share_pct;
        self.protocol_version = prev.protocol_version;
        self.pow_first_contact = prev.pow_first_contact;
        self.maintenance_mode = prev.maintenance_mode;
        self.escrow_mode = prev.escrow_mode.clone();
        self.cashu_mint_url = prev.cashu_mint_url.clone();
        self.cashu_mint_urls = prev.cashu_mint_urls.clone();
        self.cashu_escrow_locktime_days = prev.cashu_escrow_locktime_days;
        self.escrow_deadline_margin_blocks = prev.escrow_deadline_margin_blocks;
        self.payer_history_enabled = prev.payer_history_enabled;
        self.payer_declaration_required = prev.payer_declaration_required;
        self.payer_history_experienced_min_trades = prev.payer_history_experienced_min_trades;
        self.payer_history_experienced_min_days = prev.payer_history_experienced_min_days;
        self.reputation_issuer = prev.reputation_issuer.clone();
        self.reputation_import_enabled = prev.reputation_import_enabled;
        self.reputation_import_issuers = prev.reputation_import_issuers.clone();
        self.serbero = prev.serbero.clone();
        self.lnd_networks = prev.lnd_networks.clone();
        self.mostro_version = prev.mostro_version.clone();
        self.info_updated_at = prev.info_updated_at;
        self.nip65_updated_at = prev.nip65_updated_at;
    }

    /// True if this daemon advertises legacy protocol v1 (removed in protocol v2).
    pub fn is_legacy_v1(&self) -> bool {
        self.protocol_version == 1
    }

    /// True if this daemon's protocol version is not supported (`!= 2`).
    pub fn is_unsupported_protocol(&self) -> bool {
        self.protocol_version != 2
    }

    /// Human-readable incompatibility explanation when `protocol_version != 2`.
    pub fn unsupported_protocol_reason(&self) -> Option<String> {
        unsupported_protocol_reason_for(self.protocol_version)
    }

    /// True when this Cashu-mode daemon runs `mostrod < 0.21.0` (experimental escrow warning).
    pub fn is_cashu_experimental(&self) -> bool {
        self.is_cashu_escrow() && is_mostro_version_below_0_21(self.mostro_version.as_deref())
    }

    /// True if this daemon uses Cashu 2-of-3 escrow instead of Lightning hold invoices.
    pub fn is_cashu_escrow(&self) -> bool {
        self.escrow_mode
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("cashu"))
    }

    /// Safe BOLT-11 expiry duration (in seconds) for buyer payout invoices so
    /// the invoice always clears `mostro`'s `expires_at >= now + invoice_expiration_window`
    /// check even after relay latency.
    pub fn safe_invoice_expiry_secs(&self) -> u64 {
        self.invoice_expiration_window
            .unwrap_or(3600)
            .saturating_add(3600)
            .max(7200)
    }

    /// All configured Cashu mint URLs (falls back to legacy single `cashu_mint_url`),
    /// strictly filtered and canonicalized via `canonicalize_escrow_mint_url`.
    pub fn all_cashu_mint_urls(&self) -> Vec<String> {
        let raw: Vec<String> = if !self.cashu_mint_urls.is_empty() {
            self.cashu_mint_urls.clone()
        } else {
            self.cashu_mint_url.iter().cloned().collect()
        };
        let mut out = Vec::with_capacity(raw.len());
        for u in raw {
            if let Ok(canon) = nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&u)
                && !out.iter().any(|e| e == &canon)
            {
                out.push(canon);
            }
        }
        out
    }

    /// Resolve the wire transport (`mostro-core 0.18` speaks protocol v2 NIP-44 direct).
    pub fn transport(&self) -> Transport {
        transport_from_protocol_version(self.protocol_version)
    }

    /// Effective NIP-13 PoW difficulty for an outbound Mostro action.
    ///
    /// Mirrors the daemon's v2 spam-gate first-contact lane: every action that
    /// may arrive from a sender not currently in the active-trade cache mines
    /// `max(pow, pow_first_contact)` so the daemon never silently drops it.
    pub fn effective_pow_for_action(&self, action: &Action) -> u8 {
        if matches!(
            action,
            Action::NewOrder
                | Action::TakeBuy
                | Action::TakeSell
                | Action::RestoreSession
                | Action::LastTradeIndex
                | Action::Orders
                | Action::UserInfo
                | Action::AddBondInvoice
                | Action::RateUser
                | Action::AdminTakeDispute
                | Action::AdminOrderInfo
                | Action::AdminAddSolver
                | Action::AdminSettle
                | Action::AdminCancel
                | Action::TradePubkey
                | Action::ExportReputation
                | Action::ImportReputation
                | Action::DeclarePayer
        ) {
            self.pow.max(self.pow_first_contact.unwrap_or(self.pow))
        } else {
            self.pow
        }
    }

    /// Sender-aware NIP-13 PoW difficulty for an outbound Mostro action.
    ///
    /// Upgrades any in-flight follow-up action (`Cancel`, `AddInvoice`,
    /// `FiatSent`, `Release`, `Dispute`, `AddCashuEscrow`, etc.) to
    /// `max(pow, pow_first_contact)` while `sender_trade_pubkey_hex` is inside
    /// its post-rotation / range-child `NextTrade` `SpamGate` grace window.
    pub fn effective_pow_for_action_from_sender(
        &self,
        action: &Action,
        sender_trade_pubkey_hex: Option<&str>,
    ) -> u8 {
        self.effective_pow_for_action_from_sender_at(
            action,
            sender_trade_pubkey_hex,
            crate::platform::timestamp::now_secs(),
        )
    }

    pub fn effective_pow_for_action_from_sender_at(
        &self,
        action: &Action,
        sender_trade_pubkey_hex: Option<&str>,
        now_secs: u64,
    ) -> u8 {
        let base = self.effective_pow_for_action(action);
        let needs_first_contact = sender_trade_pubkey_hex
            .is_some_and(|pk| trade_pubkey_needs_first_contact_pow_at(pk, now_secs));
        if needs_first_contact {
            base.max(self.pow_first_contact.unwrap_or(self.pow))
        } else {
            base
        }
    }
}

/// Map an advertised `protocol_version` tag value to a [`Transport`].
/// `mostro-core 0.18` (protocol v2) uses NIP-44 direct (`kind: 14`) exclusively.
pub fn transport_from_protocol_version(_protocol_version: u8) -> Transport {
    Transport::Nip44Direct
}


/// Global reactive state. Read with `MOSTRO_NODE_CONFIG()`.
pub static MOSTRO_NODE_CONFIG: GlobalSignal<Option<MostroNodeConfig>> = Signal::global(|| None);

/// Cached per-daemon capabilities & relays keyed by lowercase 64-hex daemon pubkey.
/// Enables multi-daemon trade routing (`resolve_daemon_for_trade`) and monitoring
/// without clobbering the user's currently browsed `MOSTRO_NODE_CONFIG`.
pub static KNOWN_DAEMONS: GlobalEntityStore<String, MostroNodeConfig> =
    Global::new(|| EntityMap::new(64));

/// Target daemon resolved strictly from a `Trade`'s `daemon_pubkey` (falling back
/// to the active `MOSTRO_NODE_CONFIG` only for legacy trades with an empty
/// `daemon_pubkey`). Prevents encrypting or locking funds to the wrong daemon.
#[derive(Clone, Debug)]
pub struct ResolvedDaemon {
    pub pubkey: PublicKey,
    pub pubkey_hex: String,
    pub config: MostroNodeConfig,
}

/// Record a daemon config snapshot into `KNOWN_DAEMONS` for multi-daemon routing.
pub fn record_known_daemon(cfg: &MostroNodeConfig) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let pk = cfg.pubkey.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let store = KNOWN_DAEMONS.resolve();
    if let Some(existing) = store.peek_entry(&pk)
        && existing == *cfg
    {
        return;
    }
    store.insert_entry(pk, cfg.clone());
}

/// Apply a kind-38385 `MostroNodeInfo` snapshot for any daemon (active or background)
/// into `KNOWN_DAEMONS` without clobbering `MOSTRO_NODE_CONFIG` when non-active.
pub fn record_known_daemon_info(
    pubkey_hex: &str,
    info: &MostroNodeInfo,
    relays: &[String],
    event_ts: u64,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let store = KNOWN_DAEMONS.resolve();
    let mut cfg = store
        .peek_entry(&pk)
        .or_else(|| {
            MostroNodeConfig::new(
                pk.clone(),
                if relays.is_empty() {
                    crate::stores::relay::specialty::p2p_urls::MOSTRO_DEFAULT_RELAYS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect()
                } else {
                    relays.to_vec()
                },
                info.instance_name.clone(),
            )
            .ok()
        })
        .unwrap_or_else(|| MostroNodeConfig {
            version: NODE_CONFIG_VERSION,
            pubkey: pk.clone(),
            relays: relays.to_vec(),
            label: info.instance_name.clone(),
            updated_at: event_ts,
            pow: 0,
            bond_payout_claim_window_days: default_bond_claim_window(),
            fee: None,
            min_order_amount: None,
            max_order_amount: None,
            expiration_seconds: None,
            fiat_currencies_accepted: Vec::new(),
            hold_invoice_expiration_window: None,
            hold_invoice_cltv_delta: None,
            invoice_expiration_window: None,
            bond_enabled: false,
            bond_amount_pct: None,
            bond_base_amount_sats: None,
            bond_apply_to: None,
            bond_slash_on_waiting_timeout: None,
            bond_slash_node_share_pct: None,
            protocol_version: default_protocol_version(),
            pow_first_contact: None,
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            expiration_hours: None,
            max_orders_per_response: None,
            serbero: None,
            lnd_networks: Vec::new(),
            mostro_version: None,
            info_updated_at: 0,
            nip65_updated_at: 0,
        });
    if event_ts < cfg.info_updated_at {
        return;
    }
    if !relays.is_empty() && cfg.relays.is_empty() {
        cfg.relays = relays.to_vec();
    }
    cfg.apply_info(info);
    cfg.info_updated_at = event_ts;
    store.insert_entry(pk, cfg);
}

/// Resolve the hosting Mostro daemon for `trade` (fail-closed — never silently
/// routes an action for Daemon A to Daemon B).
pub fn resolve_daemon_for_trade(
    trade: &super::trade_store::Trade,
) -> Result<ResolvedDaemon, String> {
    let active = if dioxus::core::Runtime::try_current().is_some() {
        try_get()
    } else {
        None
    };

    let target_hex = if !trade.daemon_pubkey.trim().is_empty() {
        trade.daemon_pubkey.trim().to_ascii_lowercase()
    } else if let Some(ref cfg) = active {
        cfg.pubkey.trim().to_ascii_lowercase()
    } else {
        return Err("Mostro daemon not configured for this trade.".to_string());
    };

    let pubkey = super::helpers::parse_node_pubkey(&target_hex)
        .map_err(|e| format!("Invalid hosting daemon pubkey for trade: {e}"))?;
    let pubkey_hex = pubkey.to_hex();

    // 1. Active daemon matches -> freshest NIP-65 & kind-38385 capabilities.
    if let Some(cfg) = active
        && cfg.pubkey.eq_ignore_ascii_case(&pubkey_hex)
    {
        return Ok(ResolvedDaemon {
            pubkey,
            pubkey_hex,
            config: cfg,
        });
    }

    // 2. Cached metadata from `KNOWN_DAEMONS` (merging trade's snapshotted relays if needed).
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(mut cached) = KNOWN_DAEMONS.resolve().peek_entry(&pubkey_hex)
    {
        if cached.relays.is_empty() && !trade.daemon_relays.is_empty() {
            cached.relays = trade.daemon_relays.clone();
        }
        return Ok(ResolvedDaemon {
            pubkey,
            pubkey_hex,
            config: cached,
        });
    }

    // 3. Reconstruct from trade's snapshotted `daemon_relays` -> community registry -> default relays.
    let community = super::communities::find_by_pubkey(&pubkey_hex);
    let relays = if !trade.daemon_relays.is_empty() {
        super::discovery::validate_daemon_relays(&trade.daemon_relays).unwrap_or_else(|_| {
            community
                .map(|c| c.relays.iter().map(|s| (*s).to_string()).collect())
                .unwrap_or_else(|| {
                    crate::stores::relay::specialty::p2p_urls::MOSTRO_DEFAULT_RELAYS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect()
                })
        })
    } else if let Some(c) = community {
        c.relays.iter().map(|s| (*s).to_string()).collect()
    } else {
        crate::stores::relay::specialty::p2p_urls::MOSTRO_DEFAULT_RELAYS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };

    let mut cfg = MostroNodeConfig::new(
        pubkey_hex.clone(),
        relays,
        community.map(|c| c.region.to_string()),
    )?;
    if let Some(ref mint) = trade.cashu_mint_url
        && let Ok(canon) = nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(mint)
    {
        cfg.escrow_mode = Some("cashu".to_string());
        cfg.cashu_mint_url = Some(canon.clone());
        cfg.cashu_mint_urls = vec![canon];
    }
    record_known_daemon(&cfg);

    Ok(ResolvedDaemon {
        pubkey,
        pubkey_hex,
        config: cfg,
    })
}

/// Union of relay URLs across the active daemon and every daemon hosting a
/// monitored trade (sorted and deduplicated).
pub fn monitored_daemon_relays() -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    if let Some(cfg) = try_get() {
        urls.extend(cfg.relays);
    }
    for trade in super::trade_store::monitored_trades_all_daemons() {
        if let Ok(resolved) = resolve_daemon_for_trade(&trade) {
            urls.extend(resolved.config.relays);
        }
    }
    urls.sort();
    urls.dedup();
    urls
}

/// Apply node config decoded from `MostroPrefsBlob` into memory, cache, and `KNOWN_DAEMONS`.
pub fn apply_from_blob(cfg: MostroNodeConfig) {
    let _ = storage::delete(&active_cleared_sentinel_key());
    let _ = storage::delete(CLEARED_SENTINEL_KEY);
    let _ = write_cache(&cfg);
    record_known_daemon(&cfg);
    *MOSTRO_NODE_CONFIG.write() = Some(cfg);
}

/// True when the active account explicitly cleared their configured daemon.
pub fn is_node_config_cleared() -> bool {
    let cleared_key = active_cleared_sentinel_key();
    storage::get::<bool>(&cleared_key).ok() == Some(true)
        || (cleared_key != CLEARED_SENTINEL_KEY
            && storage::get::<bool>(CLEARED_SENTINEL_KEY).ok() == Some(true))
}

/// Honor a cross-device `node_config_cleared: true` tombstone from `MostroPrefsBlob`.
pub fn apply_cleared_from_blob() {
    clear_cache();
    let _ = storage::set(&active_cleared_sentinel_key(), &true);
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_NODE_CONFIG.write() = None;
        *MOSTRO_NODE_INFO.write() = None;
    }
}

fn active_cache_key() -> String {
    let pk = dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey());
    nostrblue_core::lifecycle::mostro_storage_keys::node_config_key(pk.as_deref())
}

fn active_cleared_sentinel_key() -> String {
    let pk = dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey());
    nostrblue_core::lifecycle::mostro_storage_keys::node_config_cleared_key(pk.as_deref())
}

/// Load from local cache (per-account scoped with one-time migration from legacy unscoped key).
fn read_cache() -> Option<MostroNodeConfig> {
    let scoped = active_cache_key();
    if let Ok(json) = storage::get::<String>(&scoped)
        && let Ok(cfg) = serde_json::from_str::<MostroNodeConfig>(&json)
    {
        return Some(cfg);
    }
    if scoped != CACHE_KEY
        && let Ok(json) = storage::get::<String>(CACHE_KEY)
        && let Ok(cfg) = serde_json::from_str::<MostroNodeConfig>(&json)
    {
        let _ = storage::set(&scoped, &json);
        let _ = storage::delete(CACHE_KEY);
        return Some(cfg);
    }
    None
}

fn write_cache(cfg: &MostroNodeConfig) -> Result<(), String> {
    let json = serde_json::to_string(cfg)
        .map_err(|e| format!("failed to serialize node config: {e}"))?;
    let scoped = active_cache_key();
    storage::set(&scoped, &json).map_err(|e| format!("failed to cache node config: {e}"))
}

fn clear_cache_for(account_pubkey: Option<&str>) {
    let scoped = nostrblue_core::lifecycle::mostro_storage_keys::node_config_key(account_pubkey);
    let _ = storage::delete(&scoped);
    let _ = storage::delete(CACHE_KEY);
}

fn clear_cache() {
    let pk = dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey());
    clear_cache_for(pk.as_deref());
}


/// Load the cached config synchronously into the global signal.
/// Call this during app init (alongside the other NIP-78 first-loaders)
/// for instant availability in the UI.
pub fn init_from_cache() {
    if MOSTRO_NODE_CONFIG.peek().is_some() {
        return;
    }
    let cleared_key = active_cleared_sentinel_key();
    if let Some(cfg) = read_cache() {
        let _ = storage::delete(&cleared_key);
        let _ = storage::delete(CLEARED_SENTINEL_KEY);
        record_known_daemon(&cfg);
        *MOSTRO_NODE_CONFIG.write() = Some(cfg);
        return;
    }
    if storage::get::<bool>(&cleared_key).ok() == Some(true)
        || (cleared_key != CLEARED_SENTINEL_KEY
            && storage::get::<bool>(CLEARED_SENTINEL_KEY).ok() == Some(true))
    {
        return;
    }
    if let Some(default) = super::communities::default_node_config() {
        record_known_daemon(&default);
        *MOSTRO_NODE_CONFIG.write() = Some(default);
    }
}


/// Authenticate and apply a kind-38385 daemon info event to the current node
/// config + `MOSTRO_NODE_INFO`.
///
/// Security: verifies `event.pubkey` matches the configured daemon pubkey and
/// rejects older revisions (`event.created_at < cfg.info_updated_at`) so a
/// spoofed or stale relay event cannot alter PoW, fees, or capabilities.
pub fn update_pow_from_event(event: &NostrEvent) {
    if event.kind.as_u16() != 38385 {
        return;
    }
    let event_ts = event.created_at.as_secs();
    let expected_pk = MOSTRO_NODE_CONFIG
        .peek()
        .as_ref()
        .and_then(|c| super::helpers::parse_node_pubkey(&c.pubkey).ok());
    let Some(expected_pk) = expected_pk else {
        return;
    };
    let info = match MostroNodeInfo::from_event(event) {
        Some(i) => i,
        None => return,
    };

    // Always record into `KNOWN_DAEMONS` even for non-active daemons so
    // multi-daemon trade routing inherits fresh capabilities.
    record_known_daemon_info(&event.pubkey.to_hex(), &info, &[], event_ts);

    if event.pubkey != expected_pk {
        log::debug!(
            "Recorded kind-38385 info for non-active daemon {} in KNOWN_DAEMONS",
            event.pubkey
        );
        return;
    }

    let already_applied = MOSTRO_NODE_CONFIG
        .peek()
        .as_ref()
        .is_some_and(|c| c.info_updated_at > 0 && event_ts <= c.info_updated_at);
    if already_applied && MOSTRO_NODE_INFO.peek().is_some() {
        return;
    }

    let mut updated_cfg = None;
    if let Some(ref mut cfg) = *MOSTRO_NODE_CONFIG.write() {
        if cfg.info_updated_at > 0 && event_ts < cfg.info_updated_at {
            return;
        }
        cfg.apply_info(&info);
        cfg.info_updated_at = event_ts;
        let _ = write_cache(cfg);
        updated_cfg = Some(cfg.clone());
    }
    if let Some(ref cfg) = updated_cfg {
        record_known_daemon(cfg);
    }

    *MOSTRO_NODE_INFO.write() = Some(info);
}

/// Global signal holding the last-seen kind 38385 node info.
pub static MOSTRO_NODE_INFO: GlobalSignal<Option<MostroNodeInfo>> = Signal::global(|| None);

/// Persist a new node config locally and enqueue a debounced save of the
/// unified encrypted `MostroPrefsBlob` (`nostr.blue/p2p`).
pub async fn save_config(cfg: MostroNodeConfig) -> Result<(), String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }

    write_cache(&cfg)?;
    let _ = storage::delete(&active_cleared_sentinel_key());
    let _ = storage::delete(CLEARED_SENTINEL_KEY);
    record_known_daemon(&cfg);
    *MOSTRO_NODE_CONFIG.write() = Some(cfg);

    if super::keys::try_get().is_some()
        && let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
    {
        port.enqueue_mostro_prefs().await;
    }

    Ok(())
}

/// Convenience accessor.
pub fn try_get() -> Option<MostroNodeConfig> {
    MOSTRO_NODE_CONFIG.read().clone()
}

/// Phase 6.4: client-side validation warnings for a take/create attempt.
///
/// Returns a list of warning strings (empty if all checks pass). These are
/// advisory — the caller should surface them as toasts, not block the action.
/// The daemon will ultimately reject invalid takes via `CantDo`.
pub fn validate_against_node_limits(
    fiat_code: &str,
    sats_amount: Option<i64>,
    fiat_amount: Option<f64>,
    user_role: &str,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let cfg = match try_get() {
        Some(c) => c,
        None => return warnings,
    };

    if let Some(reason) = cfg.unsupported_protocol_reason() {
        warnings.push(reason);
    }

    if cfg.maintenance_mode {
        warnings.push(
            "This daemon is currently in maintenance mode and is not accepting new orders or takes."
                .to_string(),
        );
    }

    if cfg.is_cashu_escrow() {
        let mints = cfg.all_cashu_mint_urls();
        let mint_note = if mints.is_empty() {
            "any Cashu mint".to_string()
        } else {
            mints.join(", ")
        };
        warnings.push(format!(
            "This daemon uses Cashu 2-of-3 escrow ({mint_note}). Verify Cashu escrow trading is enabled on the daemon before locking funds."
        ));
    }

    // Currency check.
    if !cfg.fiat_currencies_accepted.is_empty()
        && !cfg
            .fiat_currencies_accepted
            .iter()
            .any(|c| c.eq_ignore_ascii_case(fiat_code))
    {
        warnings.push(format!(
            "Currency {fiat_code} is not in this daemon's accepted list: {}",
            cfg.fiat_currencies_accepted.join(", ")
        ));
    }

    // Sats amount range check (fixed-price orders OR market-price orders estimated from fiat).
    let effective_sats: Option<i64> = match sats_amount {
        Some(s) if s > 0 => Some(s),
        _ => fiat_amount
            .filter(|f| *f > 0.0 && f.is_finite())
            .and_then(|f| crate::services::btc_price::fiat_to_sats(f, fiat_code))
            .map(|s| s.min(i64::MAX as u64) as i64),
    };
    if let Some(sats) = effective_sats
        && sats > 0
    {
        if let Some(min) = cfg.min_order_amount
            && (sats as u64) < min
        {
            warnings.push(format!(
                "Order amount (~{sats} sats) is below this daemon's minimum ({min} sats)"
            ));
        }
        if let Some(max) = cfg.max_order_amount
            && (sats as u64) > max
        {
            warnings.push(format!(
                "Order amount (~{sats} sats) exceeds this daemon's maximum ({max} sats)"
            ));
        }
    }

    // Bond warning: if bonds are enabled and apply_to matches the user's
    // role, warn about the bond cost AND the slash policy. Phase 3a
    // (pre-take/create disclosure): clients that only reveal bond details
    // AFTER the daemon requests payment leave the user committed before
    // they learn the slash risk; surfacing it up front is a genuine UX
    // improvement.
    if cfg.bond_enabled
        && let Some(ref apply_to) = cfg.bond_apply_to {
            let needs_bond = match apply_to.as_str() {
                "both" => true,
                "take" => user_role == "taker",
                "make" => user_role == "maker",
                _ => false,
            };
            if needs_bond {
                // Bond cost: `bond_amount_pct` is a unitless fraction (0.01 = 1%).
                let cost_str = match (cfg.bond_amount_pct, cfg.bond_base_amount_sats) {
                    (Some(pct), Some(base)) => {
                        format!("{:.2}% of order (min {base} sats)", pct * 100.0)
                    }
                    (Some(pct), None) => format!("{:.2}% of order", pct * 100.0),
                    (None, Some(base)) => format!("{base} sats"),
                    (None, None) => "configurable".to_string(),
                };
                warnings.push(format!(
                    "This daemon requires an anti-abuse bond ({cost_str}) for \
                     {user_role}s. The bond is locked (held, not spent) and \
                     refunded on successful completion."
                ));
                // Slash-on-timeout: the key risk disclosure mobile makes in
                // its About screen. Here it's surfaced proactively.
                if let Some(slash_timeout) = cfg.bond_slash_on_waiting_timeout
                    && slash_timeout {
                        let node_share = cfg
                            .bond_slash_node_share_pct
                            .map(|p| {
                                let pct = (p * 100.0).round() as u32;
                                format!(" the node keeps {pct}% and the counterparty receives the rest")
                            })
                            .unwrap_or_default();
                        warnings.push(format!(
                            "⚠ If you let this order time out in a waiting \
                             state (e.g. don't pay or don't provide an invoice \
                             in time), your bond will be slashed — forfeited \
                             permanently.{node_share}"
                        ));
                    }
                // Claim window: only relevant if you're the honest party on a
                // slash, but worth knowing upfront.
                if cfg.bond_payout_claim_window_days > 0 && cfg.bond_payout_claim_window_days != 15 {
                    warnings.push(format!(
                        "If a counterparty is slashed, you'll have \
                         {} days to claim your share of their bond.",
                        cfg.bond_payout_claim_window_days
                    ));
                }
            }
        }

    warnings
}

/// Fetch the daemon's NIP-65 relay list (kind 10002) and update the node
/// config's relay list if it differs from what we have cached.
pub async fn sync_relays_from_nip65() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let cfg = try_get().ok_or("Node not configured")?;
    let pk = PublicKey::from_hex(&cfg.pubkey)
        .or_else(|_| PublicKey::from_bech32(&cfg.pubkey))
        .map_err(|e| format!("Bad daemon pubkey: {e}"))?;
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let filter = Filter::new().author(pk).kind(Kind::Custom(10002)).limit(1);

    // Query BOTH DISCOVERY-only NIP-65 indexers (sanctioned path) AND the
    // daemon's own relays in parallel so kind-10002 relay updates are never missed.
    let indexer_fut = crate::stores::relay::nip65::fetch_events_from_indexers(
        &client,
        filter.clone(),
        std::time::Duration::from_secs(5),
    );
    let daemon_fut = super::client::fetch_from_daemon_relays(
        &cfg.relays,
        vec![filter],
        nostr_client::FetchProfile::Ui,
    );
    let (indexer_res, daemon_res) = futures::future::join(indexer_fut, daemon_fut).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let mut events = indexer_res.unwrap_or_default();
    if let Ok(daemon_events) = daemon_res {
        events.extend(daemon_events);
    }
    let Some(event) = events
        .iter()
        .filter(|e| e.pubkey == pk && e.verify().is_ok())
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.id.cmp(&a.id)))
    else {
        return Ok(());
    };
    update_relays_from_nip65_event(event)
}

/// Update the cached node config's relay list from a kind 10002 (NIP-65)
/// event received via subscription or fetch.
///
/// Security: authenticates `event.pubkey` against the configured daemon and
/// rejects older `created_at` events so spoofed/stale NIP-65 events cannot
/// redirect daemon traffic to attacker relays.
pub fn update_relays_from_nip65_event(event: &NostrEvent) -> Result<(), String> {
    if event.kind.as_u16() != 10002 {
        return Ok(());
    }
    if event.verify().is_err() {
        log::warn!("Ignoring kind-10002 NIP-65 relay list with invalid signature");
        return Ok(());
    }
    let mut cfg = try_get().ok_or("Node not configured")?;
    let expected_pk = super::helpers::parse_node_pubkey(&cfg.pubkey)?;
    if event.pubkey != expected_pk {
        log::debug!(
            "Ignoring kind-10002 relay list from non-active daemon {}",
            event.pubkey
        );
        return Ok(());
    }
    let event_ts = event.created_at.as_secs();
    if event_ts < cfg.nip65_updated_at {
        return Ok(());
    }
    let raw_relays: Vec<String> = event
        .tags
        .iter()
        .filter_map(|t| {
            if t.kind() == "r" {
                t.content().map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    if raw_relays.is_empty() {
        return Ok(());
    }
    let mut new_relays = match super::discovery::validate_nip65_daemon_relays(&raw_relays) {
        Ok(valid) => valid,
        Err(e) => {
            log::warn!("Ignoring invalid NIP-65 daemon relay list: {e}");
            return Ok(());
        }
    };
    new_relays.sort();
    new_relays.dedup();
    let mut old_relays = cfg.relays.clone();
    old_relays.sort();
    if new_relays == old_relays {
        if event_ts > cfg.nip65_updated_at {
            cfg.nip65_updated_at = event_ts;
            let _ = write_cache(&cfg);
            record_known_daemon(&cfg);
            *MOSTRO_NODE_CONFIG.write() = Some(cfg);
        }
        return Ok(());
    }
    log::info!(
        "NIP-65 relay list changed: {} relays (was {})",
        new_relays.len(),
        old_relays.len()
    );
    cfg.relays = new_relays;
    cfg.nip65_updated_at = event_ts;
    cfg.updated_at = crate::platform::timestamp::now_secs();
    write_cache(&cfg)?;
    record_known_daemon(&cfg);
    *MOSTRO_NODE_CONFIG.write() = Some(cfg);
    if dioxus::core::Runtime::try_current().is_some() {
        let session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "mostro_nip65_relay_refresh",
            async move {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                super::client::ensure_node_relays_connected().await;
                super::client::restart_monitors_for_daemon_switch().await;
                if auth_store::is_authenticated()
                    && super::keys::try_get().is_some()
                    && let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
                {
                    port.enqueue_mostro_prefs().await;
                }
            },
        );
    }
    Ok(())
}

/// Clear the saved daemon: stop active monitors, publish a NIP-09 deletion for
/// the legacy kind 30078 coordinate, wipe local cache, set a sentinel +
/// cross-device `MostroPrefsBlob.node_config_cleared` tombstone to prevent
/// re-seeding or resurrecting the cleared daemon, and set the global signal to `None`.
pub async fn clear_config() -> Result<(), String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }

    super::client::unregister_monitors().await;

    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {e}"))?;

    let coord = Coordinate::new(Kind::from(30078), pubkey).identifier(NODE_CONFIG_D_TAG);
    let deletion_request = EventDeletionRequest::new()
        .coordinate(coord)
        .reason("Clearing daemon configuration");
    let builder = deletion_request.into_event_builder();
    crate::stores::publish_queue::enqueue_builder(
        builder,
        QueueEventType::Other("p2p_node_config".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign node config deletion: {e}"))?;

    clear_cache();
    let _ = storage::set(&active_cleared_sentinel_key(), &true);
    *MOSTRO_NODE_CONFIG.write() = None;
    *MOSTRO_NODE_INFO.write() = None;

    // Also update the unified `MostroPrefsBlob` (`node_config: None`) so the
    // cleared daemon cannot resurrect on the next cross-device sync.
    if super::keys::try_get().is_some()
        && let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
        && let Err(e) = port.publish_mostro_prefs_now().await
    {
        log::debug!("clear_config: MostroPrefsBlob republish deferred: {e}");
    }
    Ok(())
}

/// Clear in-memory daemon config and metadata signals only (pure memory — safe
/// on Web Vault lock and `account_reset::reset_account_signals`).
pub fn clear_memory() {
    clear_first_contact_trade_pubkeys();
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_NODE_CONFIG.write() = None;
        *MOSTRO_NODE_INFO.write() = None;
        KNOWN_DAEMONS.resolve().clear_entries();
    }
}

/// Wipe the local cache and global signals for a specific account (used on logout).
pub fn reset_for_account(account_pubkey: Option<&str>) {
    clear_cache_for(account_pubkey);
    let cleared = nostrblue_core::lifecycle::mostro_storage_keys::node_config_cleared_key(
        account_pubkey,
    );
    let _ = storage::delete(&cleared);
    let _ = storage::delete(CLEARED_SENTINEL_KEY);
    clear_memory();
}

/// Wipe the local cache and global signals for the active account.
pub fn reset() {
    let pk = dioxus::core::Runtime::try_current().and_then(|_| auth_store::get_pubkey());
    reset_for_account(pk.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_d_tag_matches_convention() {
        assert!(NODE_CONFIG_D_TAG.starts_with("nostr.blue/"));
        assert!(NODE_CONFIG_D_TAG.ends_with("/node"));
    }

    #[test]
    fn test_version_is_positive() {
        const {
            assert!(NODE_CONFIG_VERSION >= 1);
        }
    }

    #[test]
    fn test_node_config_serde_roundtrip() {
        let cfg = MostroNodeConfig {
            version: NODE_CONFIG_VERSION,
            pubkey: "npub1...".to_string(),
            relays: vec!["wss://relay.example.com".to_string()],
            label: Some("Test".to_string()),
            updated_at: 1_700_000_000,
            pow: 0,
            bond_payout_claim_window_days: 30,
            fee: Some(0.003),
            min_order_amount: Some(1000),
            max_order_amount: Some(500000),
            expiration_seconds: Some(900),
            fiat_currencies_accepted: vec!["USD".to_string(), "EUR".to_string()],
            hold_invoice_expiration_window: Some(86400),
            hold_invoice_cltv_delta: Some(144),
            invoice_expiration_window: Some(3600),
            bond_enabled: true,
            bond_amount_pct: Some(0.01),
            bond_base_amount_sats: Some(1000),
            bond_apply_to: Some("take".to_string()),
            bond_slash_on_waiting_timeout: Some(false),
            bond_slash_node_share_pct: Some(0.5),
            protocol_version: 2,
            pow_first_contact: Some(16),
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            expiration_hours: None,
            max_orders_per_response: None,
            serbero: None,
            lnd_networks: Vec::new(),
            mostro_version: None,
            info_updated_at: 0,
            nip65_updated_at: 0,
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: MostroNodeConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.version, cfg.version);
        assert_eq!(parsed.pubkey, cfg.pubkey);
        assert_eq!(parsed.relays, cfg.relays);
        assert_eq!(parsed.label, cfg.label);
        assert_eq!(parsed.updated_at, cfg.updated_at);
        assert_eq!(parsed.bond_payout_claim_window_days, 30);
        assert_eq!(parsed.fee, Some(0.003));
        assert_eq!(parsed.bond_enabled, cfg.bond_enabled);
        assert_eq!(parsed.bond_apply_to.as_deref(), Some("take"));
        // Phase 2: transport fields survive serde roundtrip.
        assert_eq!(parsed.protocol_version, 2);
        assert_eq!(parsed.pow_first_contact, Some(16));
    }

    #[test]
    fn test_new_rejects_empty_relays() {
        // The constructor checks relays.is_empty() and returns Err before
        // calling now_secs(). This is a pure logic test, no time required.
        let result = MostroNodeConfig::new("npub1...".to_string(), Vec::new(), None);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("at least one relay"));
    }

    #[test]
    fn test_new_accepts_valid_config() {
        // Build directly to avoid WASM-only now_secs() in native tests.
        let cfg = MostroNodeConfig {
            version: NODE_CONFIG_VERSION,
            pubkey: "npub1...".to_string(),
            relays: vec!["wss://relay.example.com".to_string()],
            label: None,
            updated_at: 1_700_000_000,
            pow: 0,
            bond_payout_claim_window_days: 30,
            fee: None,
            min_order_amount: None,
            max_order_amount: None,
            expiration_seconds: None,
            fiat_currencies_accepted: Vec::new(),
            hold_invoice_expiration_window: None,
            hold_invoice_cltv_delta: None,
            invoice_expiration_window: None,
            bond_enabled: false,
            bond_amount_pct: None,
            bond_base_amount_sats: None,
            bond_apply_to: None,
            bond_slash_on_waiting_timeout: None,
            bond_slash_node_share_pct: None,
            protocol_version: 1,
            pow_first_contact: None,
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            expiration_hours: None,
            max_orders_per_response: None,
            serbero: None,
            lnd_networks: Vec::new(),
            mostro_version: None,
            info_updated_at: 0,
            nip65_updated_at: 0,
        };
        assert_eq!(cfg.version, NODE_CONFIG_VERSION);
        assert!(!cfg.relays.is_empty());
    }

    #[test]
    fn test_effective_pow_covers_restore_and_user_info() {
        let cfg = MostroNodeConfig {
            version: NODE_CONFIG_VERSION,
            pubkey: "00".repeat(32),
            relays: vec!["wss://relay.example.com".to_string()],
            label: None,
            updated_at: 1_700_000_000,
            pow: 4,
            bond_payout_claim_window_days: 30,
            fee: None,
            min_order_amount: None,
            max_order_amount: None,
            expiration_seconds: None,
            fiat_currencies_accepted: Vec::new(),
            hold_invoice_expiration_window: None,
            hold_invoice_cltv_delta: None,
            invoice_expiration_window: None,
            bond_enabled: false,
            bond_amount_pct: Some(0.01),
            bond_base_amount_sats: None,
            bond_apply_to: None,
            bond_slash_on_waiting_timeout: None,
            bond_slash_node_share_pct: None,
            protocol_version: 2,
            pow_first_contact: Some(12),
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            expiration_hours: None,
            max_orders_per_response: None,
            serbero: None,
            lnd_networks: Vec::new(),
            mostro_version: None,
            info_updated_at: 0,
            nip65_updated_at: 0,
        };
        use mostro_core::prelude::Action;
        assert_eq!(cfg.effective_pow_for_action(&Action::NewOrder), 12);
        assert_eq!(cfg.effective_pow_for_action(&Action::RestoreSession), 12);
        assert_eq!(cfg.effective_pow_for_action(&Action::LastTradeIndex), 12);
        assert_eq!(cfg.effective_pow_for_action(&Action::Orders), 12);
        assert_eq!(cfg.effective_pow_for_action(&Action::UserInfo), 12);
        assert_eq!(cfg.effective_pow_for_action(&Action::FiatSent), 4);
        assert_eq!(format!("{:.1}%", cfg.bond_amount_pct.unwrap() * 100.0), "1.0%");
    }

    #[test]
    fn test_update_pow_rejects_foreign_author_and_stale_timestamp() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let daemon = nostr::key::Keys::generate();
        let attacker = nostr::key::Keys::generate();
        let cfg = MostroNodeConfig {
            version: NODE_CONFIG_VERSION,
            pubkey: daemon.public_key().to_hex(),
            relays: vec!["wss://relay.example.com".to_string()],
            label: None,
            updated_at: 100,
            pow: 2,
            bond_payout_claim_window_days: 30,
            fee: None,
            min_order_amount: None,
            max_order_amount: None,
            expiration_seconds: None,
            fiat_currencies_accepted: Vec::new(),
            hold_invoice_expiration_window: None,
            hold_invoice_cltv_delta: None,
            invoice_expiration_window: None,
            bond_enabled: false,
            bond_amount_pct: None,
            bond_base_amount_sats: None,
            bond_apply_to: None,
            bond_slash_on_waiting_timeout: None,
            bond_slash_node_share_pct: None,
            protocol_version: 2,
            pow_first_contact: None,
            maintenance_mode: false,
            escrow_mode: None,
            cashu_mint_url: None,
            cashu_mint_urls: Vec::new(),
            cashu_escrow_locktime_days: None,
            escrow_deadline_margin_blocks: None,
            payer_history_enabled: None,
            payer_declaration_required: None,
            payer_history_experienced_min_trades: None,
            payer_history_experienced_min_days: None,
            reputation_issuer: None,
            reputation_import_enabled: false,
            reputation_import_issuers: Vec::new(),
            expiration_hours: None,
            max_orders_per_response: None,
            serbero: None,
            lnd_networks: Vec::new(),
            mostro_version: None,
            info_updated_at: 200,
            nip65_updated_at: 0,
        };
        *MOSTRO_NODE_CONFIG.write() = Some(cfg);

        use nostr::prelude::*;
        // Foreign author event with newer timestamp must be ignored.
        let forged = EventBuilder::new(Kind::Custom(38385), "")
            .custom_created_at(Timestamp::from(500))
            .tag(Tag::parse(["d", &attacker.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["pow", "20"]).unwrap())
            .finalize(&attacker)
            .unwrap();
        update_pow_from_event(&forged);
        assert_eq!(MOSTRO_NODE_CONFIG.read().as_ref().unwrap().pow, 2);

        // Stale event from real daemon (created_at 150 < 200) must be ignored.
        let stale = EventBuilder::new(Kind::Custom(38385), "")
            .custom_created_at(Timestamp::from(150))
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["pow", "16"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        update_pow_from_event(&stale);
        assert_eq!(MOSTRO_NODE_CONFIG.read().as_ref().unwrap().pow, 2);

        // Newer event from real daemon (created_at 300 > 200) must apply.
        let fresh = EventBuilder::new(Kind::Custom(38385), "")
            .custom_created_at(Timestamp::from(300))
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["pow", "8"]).unwrap())
            .tag(Tag::parse(["maintenance_mode", "true"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        update_pow_from_event(&fresh);
        let updated = MOSTRO_NODE_CONFIG.read().clone().unwrap();
        assert_eq!(updated.pow, 8);
        assert!(updated.maintenance_mode);
        assert_eq!(updated.info_updated_at, 300);

        *MOSTRO_NODE_CONFIG.write() = None;
    }

    #[test]
    fn test_effective_pow_for_action_covers_all_first_contact_actions() {
        let mut cfg = MostroNodeConfig::new(
            "aa".repeat(32),
            vec!["wss://relay.example.com".to_string()],
            None,
        )
        .unwrap();
        cfg.pow = 2;
        cfg.pow_first_contact = Some(10);

        let first_contact_actions = [
            Action::NewOrder,
            Action::TakeSell,
            Action::TakeBuy,
            Action::RestoreSession,
            Action::LastTradeIndex,
            Action::Orders,
            Action::UserInfo,
            Action::AddBondInvoice,
            Action::RateUser,
            Action::AdminTakeDispute,
            Action::AdminOrderInfo,
            Action::AdminAddSolver,
            Action::TradePubkey,
            Action::ExportReputation,
            Action::ImportReputation,
            Action::DeclarePayer,
        ];
        for action in &first_contact_actions {
            assert_eq!(
                cfg.effective_pow_for_action(action),
                10,
                "expected pow_first_contact for {action:?}"
            );
        }

        let in_flight_actions = [
            Action::AddInvoice,
            Action::FiatSent,
            Action::Release,
            Action::Cancel,
            Action::Dispute,
            Action::AddCashuEscrow,
        ];
        for action in &in_flight_actions {
            assert_eq!(
                cfg.effective_pow_for_action(action),
                2,
                "expected base pow for in-flight {action:?}"
            );
        }

        // P2-44: follow-up actions sent from a recently rotated (`TradePubkey`) or
        // range-child (`NextTrade`) pubkey within the daemon's SpamGate grace window
        // must mine `pow_first_contact` (10) instead of base `pow` (2).
        let rotated_pk = "bb".repeat(32);
        let steady_pk = "cc".repeat(32);
        let t0 = 1_750_000_000u64;
        mark_trade_pubkey_needs_first_contact_pow_at(&rotated_pk, t0);
        for action in &in_flight_actions {
            assert_eq!(
                cfg.effective_pow_for_action_from_sender_at(action, Some(&rotated_pk), t0 + 30),
                10,
                "expected pow_first_contact for {action:?} during post-rotation SpamGate window"
            );
            assert_eq!(
                cfg.effective_pow_for_action_from_sender_at(action, Some(&steady_pk), t0 + 30),
                2,
                "unrelated trade pubkey stays on base pow for {action:?}"
            );
        }
        for action in &in_flight_actions {
            assert_eq!(
                cfg.effective_pow_for_action_from_sender_at(
                    action,
                    Some(&rotated_pk),
                    t0 + SPAM_GATE_FIRST_CONTACT_GRACE_SECS + 1
                ),
                2,
                "rotated trade pubkey returns to base pow after SpamGate grace window"
            );
        }
        clear_first_contact_trade_pubkeys();
    }

    #[test]
    fn test_node_info_from_event_rejects_mismatched_d_tag_and_parses_v20_5_tags() {
        use nostr::prelude::*;
        let daemon = Keys::generate();
        let other = Keys::generate();

        // MOSTRO-075: d-tag mismatch must be rejected even with a valid signature.
        let spoofed_d = EventBuilder::new(Kind::Custom(38385), "")
            .tag(Tag::parse(["d", &other.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        assert!(
            MostroNodeInfo::from_event(&spoofed_d).is_none(),
            "kind-38385 with d != author must be rejected"
        );

        let issuer_a = "11".repeat(32);
        let issuer_b = "22".repeat(32);
        let valid = EventBuilder::new(Kind::Custom(38385), "")
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["protocol_version", "2"]).unwrap())
            .tag(Tag::parse(["escrow_mode", "cashu"]).unwrap())
            .tag(
                Tag::parse([
                    "cashu_mint_url",
                    "HTTPS://Mint-A.Example:443/",
                    "http://127.0.0.1:3338",
                    "https://169.254.169.254/latest",
                    "https://mint-b.example",
                ])
                .unwrap(),
            )
            .tag(Tag::parse(["cashu_escrow_locktime_days", "14"]).unwrap())
            .tag(Tag::parse(["reputation_issuer", &issuer_a]).unwrap())
            .tag(Tag::parse(["reputation_import_enabled", "true"]).unwrap())
            .tag(Tag::parse(["reputation_import_issuers", &issuer_a, &issuer_b]).unwrap())
            .finalize(&daemon)
            .unwrap();

        let info = MostroNodeInfo::from_event(&valid).expect("valid kind-38385 must parse");
        assert!(!info.is_legacy_v1());
        assert_eq!(
            info.cashu_mint_url.as_deref(),
            Some("https://mint-a.example")
        );
        assert_eq!(
            info.cashu_mint_urls,
            vec![
                "https://mint-a.example".to_string(),
                "https://mint-b.example".to_string()
            ]
        );
        assert_eq!(info.cashu_escrow_locktime_days, Some(14));
        assert_eq!(info.reputation_issuer.as_deref(), Some(issuer_a.as_str()));
        assert!(info.reputation_import_enabled);
        assert_eq!(info.reputation_import_issuers, vec![issuer_a, issuer_b]);

        let mut cfg = MostroNodeConfig::new(
            daemon.public_key().to_hex(),
            vec!["wss://relay.example.com".to_string()],
            None,
        )
        .unwrap();
        cfg.apply_info(&info);
        assert!(cfg.is_cashu_escrow());
        assert_eq!(cfg.all_cashu_mint_urls().len(), 2);
    }

    #[test]
    fn test_safe_invoice_expiry_and_legacy_v1_guards() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let mut cfg = MostroNodeConfig::new(
            "aa".repeat(32),
            vec!["wss://relay.example.com".to_string()],
            None,
        )
        .unwrap();
        assert_eq!(cfg.safe_invoice_expiry_secs(), 7200);
        cfg.invoice_expiration_window = Some(3600);
        assert_eq!(cfg.safe_invoice_expiry_secs(), 7200);
        cfg.invoice_expiration_window = Some(10_800);
        assert_eq!(cfg.safe_invoice_expiry_secs(), 14_400);

        cfg.protocol_version = 1;
        assert!(cfg.is_legacy_v1());
        *MOSTRO_NODE_CONFIG.write() = Some(cfg.clone());
        assert!(!validate_against_node_limits("USD", Some(50_000), None, "maker").is_empty());

        cfg.protocol_version = 2;
        cfg.maintenance_mode = true;
        *MOSTRO_NODE_CONFIG.write() = Some(cfg.clone());
        assert!(!validate_against_node_limits("USD", Some(50_000), None, "maker").is_empty());

        cfg.maintenance_mode = false;
        cfg.min_order_amount = Some(10_000);
        cfg.max_order_amount = Some(500_000);
        *MOSTRO_NODE_CONFIG.write() = Some(cfg);
        assert!(!validate_against_node_limits("USD", Some(5_000), None, "maker").is_empty());
        assert!(validate_against_node_limits("USD", Some(50_000), None, "maker").is_empty());

        *MOSTRO_NODE_CONFIG.write() = None;
    }

    #[test]
    fn test_kind_38385_parses_payer_policy_and_escrow_margin_tags() {
        let daemon = nostr::key::Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(38385), "")
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["payer_history_enabled", "true"]).unwrap())
            .tag(Tag::parse(["payer_declaration_required", "true"]).unwrap())
            .tag(Tag::parse(["payer_history_experienced_min_trades", "5"]).unwrap())
            .tag(Tag::parse(["payer_history_experienced_min_days", "30"]).unwrap())
            .tag(Tag::parse(["escrow_deadline_margin_blocks", "12"]).unwrap())
            .finalize(&daemon)
            .unwrap();

        let info = MostroNodeInfo::from_event(&ev).expect("valid kind-38385");
        assert_eq!(info.payer_history_enabled, Some(true));
        assert_eq!(info.payer_declaration_required, Some(true));
        assert_eq!(info.payer_history_experienced_min_trades, Some(5));
        assert_eq!(info.payer_history_experienced_min_days, Some(30));
        assert_eq!(info.escrow_deadline_margin_blocks, Some(12));

        let mut cfg = MostroNodeConfig::new(
            daemon.public_key().to_hex(),
            vec!["wss://relay.example.com".to_string()],
            None,
        )
        .unwrap();
        cfg.apply_info(&info);
        assert_eq!(cfg.payer_history_enabled, Some(true));
        assert_eq!(cfg.payer_declaration_required, Some(true));
        assert_eq!(cfg.payer_history_experienced_min_trades, Some(5));
        assert_eq!(cfg.payer_history_experienced_min_days, Some(30));
        assert_eq!(cfg.escrow_deadline_margin_blocks, Some(12));
    }

    #[test]
    fn test_resolve_daemon_for_trade_fails_closed_on_invalid_or_missing_daemon() {
        let mut trade =
            crate::stores::mostro::trade_store::tests::default_test_trade(
                crate::stores::mostro::trade_store::TradeStatus::Active,
            );
        trade.daemon_pubkey = "not-a-valid-pubkey".to_string();
        assert!(resolve_daemon_for_trade(&trade).is_err());

        let daemon_a = nostr::key::Keys::generate().public_key().to_hex();
        trade.daemon_pubkey = daemon_a.clone();
        trade.daemon_relays = vec!["wss://custom-a.example.com".to_string()];
        let resolved = resolve_daemon_for_trade(&trade).expect("resolves snapshotted relays");
        assert_eq!(resolved.pubkey_hex, daemon_a);
        assert_eq!(
            resolved.config.relays.as_slice(),
            &["wss://custom-a.example.com/".to_string()]
        );
    }

    #[test]
    fn test_protocol_version_defaulting_and_cashu_experimental_version_check() {
        let daemon = nostr::key::Keys::generate();
        // Omitted protocol_version defaults to 1 (unsupported).
        let omitted = EventBuilder::new(Kind::Custom(38385), "")
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let info_omitted = MostroNodeInfo::from_event(&omitted).unwrap();
        assert_eq!(info_omitted.protocol_version, 1);
        assert!(info_omitted.is_unsupported_protocol());

        // Unparseable protocol_version defaults to 0 (unsupported).
        let unparseable = EventBuilder::new(Kind::Custom(38385), "")
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["protocol_version", "abc"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let info_bad = MostroNodeInfo::from_event(&unparseable).unwrap();
        assert_eq!(info_bad.protocol_version, 0);
        assert!(info_bad.is_unsupported_protocol());

        // Future protocol_version 3 is also rejected (`!= 2`).
        let v3 = EventBuilder::new(Kind::Custom(38385), "")
            .tag(Tag::parse(["d", &daemon.public_key().to_hex()]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "info"]).unwrap())
            .tag(Tag::parse(["protocol_version", "3"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let info_v3 = MostroNodeInfo::from_event(&v3).unwrap();
        assert_eq!(info_v3.protocol_version, 3);
        assert!(info_v3.is_unsupported_protocol());

        // Cashu experimental threshold (`mostrod < 0.21.0`).
        assert!(is_mostro_version_below_0_21(None));
        assert!(is_mostro_version_below_0_21(Some("0.20.5")));
        assert!(is_mostro_version_below_0_21(Some("v0.20.9-rc1")));
        assert!(!is_mostro_version_below_0_21(Some("0.21.0")));
        assert!(!is_mostro_version_below_0_21(Some("1.0.0")));
    }
}
