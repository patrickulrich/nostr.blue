//! Mostro P2P user settings.
//!
//! Mostro-specific user preferences:
//! - Default fiat currency
//! - Default Lightning address
//! - Notification toggles (trade updates, chat, dispute, sound, vibration)
//! - Trade history expiration period
//!
//! They live in the unified Mostro preference blob (`nostr.blue/p2p`, see
//! `user_prefs`), encrypted with the Mostro identity key. A localStorage
//! cache (`init_from_cache`) gives instant UI at boot.
//!
//! They used to be a standalone kind 30078 event with d-tag
//! `nostr.blue/p2p/settings`. That event is no longer written; it is still
//! read, for an account that has no unified blob yet
//! ([`load_legacy_settings`]).

use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, Kind};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::platform::storage;
use crate::stores::{auth_store, nostr_client};
use crate::stores::ui::sidebar_store::Nip78LoadState;

const APP_DATA_KIND: u16 = 30078;
/// d-tag of the legacy standalone settings event. Read only, as a migration
/// fallback; never written.
const P2P_SETTINGS_D_TAG: &str = "nostr.blue/p2p/settings";
const P2P_SETTINGS_STORAGE_KEY: &str = "nostr_blue_p2p_settings";
const P2P_SETTINGS_ENCRYPTED_PREFIX: &str = "mostro_p2p_settings_v2_";

/// Schema version — bump when the struct changes.
const SETTINGS_VERSION: u32 = 1;

/// Default trade-history expiration in days (0 = never expire).
const DEFAULT_TRADE_HISTORY_DAYS: u32 = 30;

/// Default public Blossom servers that accept opaque `application/octet-stream`
/// encrypted blobs signed by ephemeral per-trade keys (`M21`).
pub const DEFAULT_MOSTRO_BLOSSOM_SERVERS: &[&str] = &[
    "https://cdn.hzrd149.com",
    "https://nostr.download",
    "https://blossom-01.uid.ovh",
    "https://files.sovbit.host",
    "https://blssm.us",
];

/// User-configurable Mostro P2P preferences.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MostroSettings {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Preferred fiat currency for order creation/filtering (ISO 4217).
    #[serde(default)]
    pub default_fiat_code: Option<String>,
    /// Preferred Lightning Address (user@domain.com) for auto-fill on
    /// sell-take and buy-order invoice fields.
    #[serde(default)]
    pub default_ln_address: Option<String>,
    /// Whether to surface local notifications for trade status updates
    /// (PayInvoice, FiatSentOk, Released, etc.).
    #[serde(default = "default_true")]
    pub notify_trade_updates: bool,
    /// Whether to surface local notifications for P2P chat messages.
    #[serde(default = "default_true")]
    pub notify_chat_messages: bool,
    /// Whether to surface local notifications for dispute updates
    /// (solver assigned, admin settled/canceled, etc.).
    #[serde(default = "default_true")]
    pub notify_dispute_updates: bool,
    /// Play a sound with notifications.
    #[serde(default)]
    pub notify_sound: bool,
    /// Vibrate with notifications (mobile only).
    #[serde(default)]
    pub notify_vibration: bool,
    /// Hide fiat amounts, payment methods, and order IDs in OS notification
    /// previews (shows a generic "Mostro Trade Update" prompt instead while
    /// keeping full detail inside the in-app Activity feed).
    #[serde(default)]
    pub hide_notification_previews: bool,
    /// Trade history expiration in days. 0 = never expire. Controls the
    /// cleanup loop's `MAX_AGE_SECS`.
    #[serde(default = "default_trade_history_days")]
    pub trade_history_expiration_days: u32,
    /// Opt-in push server URL for waking peer devices on chat messages
    /// (e.g. `https://push.mostro.network`). Disabled (`None`) by default
    /// for privacy — no third-party HTTP pings are sent unless configured.
    #[serde(default)]
    pub push_server_url: Option<String>,
    /// Custom Scruple Electrum JSON-RPC 2.0 endpoint URL (defaults to `https://electrum.scruple.money/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_electrum_url: Option<String>,
    /// Custom Scruple block explorer base URL (defaults to `https://explorer.scruple.money`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_explorer_url: Option<String>,
    /// Recommended confirmation count on Scruple L1 before releasing BTC (default: 2).
    #[serde(default = "default_scruple_required_confs")]
    pub scruple_required_confs: u32,
    /// Optional default Scruple Bech32m receive address (`xsl1p...` / `xsl1z...`, stored encrypted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scruple_default_address: Option<String>,
    /// Custom Blossom servers for encrypted Mostro trade/dispute attachments
    /// (`application/octet-stream`). When empty, [`DEFAULT_MOSTRO_BLOSSOM_SERVERS`]
    /// are used instead of the user's social media servers (`M21`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blossom_servers: Vec<String>,
    /// Opt-in fallback to the user's social Blossom servers if all dedicated
    /// Mostro opaque-blob servers fail (default: `false` to preserve privacy
    /// separation between social identity and P2P trade keys).
    #[serde(default)]
    pub blossom_fallback_social: bool,
}

fn default_scruple_required_confs() -> u32 {
    2
}

fn default_version() -> u32 {
    SETTINGS_VERSION
}

fn default_true() -> bool {
    true
}

fn default_trade_history_days() -> u32 {
    DEFAULT_TRADE_HISTORY_DAYS
}

impl Default for MostroSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            default_fiat_code: None,
            default_ln_address: None,
            notify_trade_updates: true,
            notify_chat_messages: true,
            notify_dispute_updates: true,
            notify_sound: false,
            notify_vibration: false,
            hide_notification_previews: false,
            trade_history_expiration_days: DEFAULT_TRADE_HISTORY_DAYS,
            push_server_url: None,
            scruple_electrum_url: None,
            scruple_explorer_url: None,
            scruple_required_confs: default_scruple_required_confs(),
            scruple_default_address: None,
            blossom_servers: Vec::new(),
            blossom_fallback_social: false,
        }
    }
}

impl MostroSettings {
    /// Strip sensitive payout/endpoint addresses before persisting to any
    /// plaintext localStorage cache; full settings live only in the encrypted
    /// per-account cache and encrypted `MostroPrefsBlob`.
    pub fn sanitized_for_plaintext_cache(&self) -> Self {
        let mut copy = self.clone();
        copy.default_ln_address = None;
        copy.push_server_url = None;
        copy.scruple_default_address = None;
        copy.blossom_servers.clear();
        copy
    }
}

/// Global reactive state. Read with `MOSTRO_SETTINGS()`.
pub static MOSTRO_SETTINGS: GlobalSignal<MostroSettings> = Signal::global(MostroSettings::default);

/// Load state for the 3-step NIP-78 pattern.
pub static MOSTRO_SETTINGS_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);

fn encrypted_cache_key_for(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .or_else(|| {
            auth_store::get_pubkey()
                .map(|pk| pk.trim().to_ascii_lowercase())
                .filter(|pk| !pk.is_empty())
        })
        .map(|pk| format!("{P2P_SETTINGS_ENCRYPTED_PREFIX}{pk}"))
}

/// Load from encrypted per-account cache first, falling back to sanitized
/// legacy cache for instant UI availability at boot.
pub fn init_from_cache() {
    if let Some(key) = encrypted_cache_key_for(None)
        && let Ok(ct) = storage::get::<String>(&key)
        && let Ok(parsed) =
            crate::stores::private_app_data::decrypt_json_from_self::<MostroSettings>(&ct)
    {
        *MOSTRO_SETTINGS.write() = parsed;
        *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
        return;
    }
    if let Ok(json) = storage::get::<String>(P2P_SETTINGS_STORAGE_KEY)
        && let Ok(parsed) = serde_json::from_str::<MostroSettings>(&json)
    {
        let had_sensitive = parsed.default_ln_address.is_some()
            || parsed.push_server_url.is_some()
            || parsed.scruple_default_address.is_some()
            || !parsed.blossom_servers.is_empty();
        *MOSTRO_SETTINGS.write() = parsed.clone();
        *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
        if had_sensitive {
            // Migrate sensitive addresses into encrypted per-account cache and
            // scrub them from the plaintext legacy key ONLY if encrypted write
            // actually succeeds (keys must already be unlocked).
            let _ = write_cache(&parsed, false);
        }
        return;
    }
    *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Pending;
}

/// Apply settings decoded from `MostroPrefsBlob` into memory and caches.
pub fn apply_from_blob(settings: MostroSettings) {
    let _ = write_cache(&settings, false);
    *MOSTRO_SETTINGS.write() = settings;
    *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Loaded;
}

/// Wipe encrypted per-account settings cache on logout.
pub fn reset_for_account(account_pubkey: Option<&str>) {
    if let Some(key) = encrypted_cache_key_for(account_pubkey) {
        let _ = storage::delete(&key);
    }
    let _ = storage::delete(P2P_SETTINGS_STORAGE_KEY);
}

/// The migration fallback: read the standalone `nostr.blue/p2p/settings`
/// event, for an account that has no unified `nostr.blue/p2p` blob yet.
///
/// `user_prefs::migration` decides whether this runs at all — only when the
/// unified blob was not applied — so there is no "already loaded" skip
/// here: a value seeded from the cache at boot must not stop the event from
/// being read. `Failed` is retried by the relay-reconnect effect.
pub async fn load_legacy_settings() -> Result<(), String> {
    {
        let state = MOSTRO_SETTINGS_STATE.read().clone();
        if state.is_loading() {
            return Ok(());
        }
        *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Loading;
    }
    let generation = auth_store::session_generation();

    let pubkey_str = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
            return Ok(());
        }
    };
    let pubkey = match nostr::key::PublicKey::from_hex(&pubkey_str) {
        Ok(pk) => pk,
        Err(_) => {
            *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
            return Ok(());
        }
    };

    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => {
            *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Failed("Client not ready".into());
            return Ok(());
        }
    };

    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(APP_DATA_KIND))
        .identifier(P2P_SETTINGS_D_TAG)
        .limit(1);
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "p2p_settings::load_settings",
    )
    .await;
    nostr_client::ensure_relays_ready(&client).await;

    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session must not apply the previous
    // account's data under the next one.
    if !auth_store::session_current(generation) {
        log::info!("P2P settings load: session changed during fetch, not applying");
        return Ok(());
    }
    match fetched {
        Ok(maybe_event) => {
            let parsed = maybe_event.as_ref().and_then(|e| evaluate_settings_event(e, &pubkey));
            if let Some(settings) = parsed {
                *MOSTRO_SETTINGS.write() = settings.clone();
                let _ = write_cache(&settings, false);
                *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Loaded;
            } else {
                // No settings event found. Distinguish "user relays not
                // applied" (Failed → retry) from "genuinely no settings"
                // (LoadedDefaults). Prevents premature default-baking.
                *MOSTRO_SETTINGS_STATE.write() =
                    if !*crate::stores::relay::USER_RELAYS_APPLIED.peek() {
                        Nip78LoadState::Failed(
                            "User relays not applied, retry needed".into(),
                        )
                    } else {
                        Nip78LoadState::LoadedDefaults
                    };
            }
            Ok(())
        }
        Err(e) => {
            log::warn!("Failed to fetch P2P settings: {e}");
            *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::Failed(e);
            Ok(())
        }
    }
}

/// Verify a NIP-78 event is a valid settings record owned by the user.
/// Phase 1.2: content may be NIP-44-encrypted (new) or plaintext (legacy).
fn evaluate_settings_event(
    event: &nostr::event::Event,
    user_pubkey: &nostr::key::PublicKey,
) -> Option<MostroSettings> {
    if event.pubkey != *user_pubkey {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }
    let parsed: MostroSettings =
        crate::stores::private_app_data::decrypt_from_self_or_legacy(&event.content).ok()?;
    if parsed.version > SETTINGS_VERSION {
        return None;
    }
    Some(parsed)
}

/// Save the current settings: the local cache, and the unified Mostro blob
/// (`nostr.blue/p2p`), which is the record — published now rather than after
/// the debounce, so a failed save is reported to the Save button.
pub async fn publish() -> Result<(), String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    let settings = MOSTRO_SETTINGS.peek().clone();
    let _ = write_cache(&settings, true);
    if crate::stores::mostro::try_get().is_none() {
        // No Mostro identity yet, so nothing can encrypt the blob. The
        // settings are kept locally and reach the blob with the next save
        // after the identity exists (it is created at terms acceptance).
        return Ok(());
    }
    match nostrblue_core::lifecycle::mostro_host_port() {
        Some(port) => port.publish_mostro_prefs_now().await,
        None => Ok(()),
    }
}

/// Persist settings to the NIP-44 encrypted per-account cache when Mostro keys
/// are ready, scrubbing sensitive fields from the plaintext boot cache ONLY once
/// encrypted storage has succeeded. Returns `true` when encrypted persistence
/// succeeded.
fn write_cache(settings: &MostroSettings, allow_pre_key_plaintext: bool) -> bool {
    let mut encrypted_saved = false;
    if let Some(enc_key) = encrypted_cache_key_for(None)
        && let Ok(ct) = crate::stores::private_app_data::encrypt_json_to_self(settings)
        && storage::set(&enc_key, &ct).is_ok()
    {
        encrypted_saved = true;
    }

    if encrypted_saved {
        // Encrypted cache holds the full payload — keep only non-sensitive UI
        // preferences in the plaintext boot cache.
        let sanitized = settings.sanitized_for_plaintext_cache();
        if let Ok(json) = serde_json::to_string(&sanitized) {
            let _ = storage::set(P2P_SETTINGS_STORAGE_KEY, &json);
        }
        return true;
    }

    let has_sensitive = settings.default_ln_address.is_some()
        || settings.push_server_url.is_some()
        || settings.scruple_default_address.is_some()
        || !settings.blossom_servers.is_empty();

    if !has_sensitive {
        let sanitized = settings.sanitized_for_plaintext_cache();
        if let Ok(json) = serde_json::to_string(&sanitized) {
            let _ = storage::set(P2P_SETTINGS_STORAGE_KEY, &json);
        }
    } else if allow_pre_key_plaintext {
        // Explicit user save before Mostro keys exist (pre-ToS): retain full
        // settings locally until Mostro keys initialize and migrate them into
        // the encrypted cache.
        if let Ok(json) = serde_json::to_string(settings) {
            let _ = storage::set(P2P_SETTINGS_STORAGE_KEY, &json);
        }
    }
    // Otherwise (`!encrypted_saved && has_sensitive && !allow_pre_key_plaintext`):
    // leave any existing legacy plaintext key intact so a pre-unlock boot read
    // never destroys sensitive fields.
    false
}

/// Reset in-memory Mostro settings signals without touching disk (safe on Vault lock & reset).
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_SETTINGS.write() = MostroSettings::default();
        *MOSTRO_SETTINGS_STATE.write() = Nip78LoadState::default();
    }
}

/// Convenience: get the default fiat code, falling back to "USD".
pub fn default_fiat_or_usd() -> String {
    MOSTRO_SETTINGS
        .read()
        .default_fiat_code
        .clone()
        .unwrap_or_else(|| "USD".to_string())
}

/// Convenience: get the default LN address if set.
pub fn default_ln_address() -> Option<String> {
    MOSTRO_SETTINGS.read().default_ln_address.clone()
}

/// Convenience: get the trade-history expiration in days.
pub fn trade_history_expiration_days() -> u32 {
    MOSTRO_SETTINGS.peek().trade_history_expiration_days
}

/// Convenience: whether sensitive trade details should be masked in OS notification previews.
pub fn hide_notification_previews() -> bool {
    MOSTRO_SETTINGS.peek().hide_notification_previews
}

/// Phase 7.4: determine whether a Mostro action should produce a local
/// notification based on the user's per-category toggles. Used by Phase 9's
/// notification mapper to gate notifications before they reach the platform
/// notification API.
///
/// Categories:
/// - `Trade`: PayInvoice, PayBondInvoice, AddInvoice, FiatSentOk, Released,
///   Canceled, HoldInvoicePaymentSettled, PurchaseCompleted, PaymentFailed,
///   BuyerTookOrder, InvoiceUpdated, HoldInvoicePaymentAccepted,
///   HoldInvoicePaymentCanceled, WaitingSellerToPay, WaitingBuyerInvoice,
///   BondSlashed, BondInvoiceAccepted, BondPayoutCompleted
/// - `Dispute`: DisputeInitiatedByYou/Peer, AdminTookDispute, AdminCanceled,
///   AdminSettled, CooperativeCancel*
/// - `Chat`: SendDm, TradePubkey
/// - `Rate`: Rate, RateReceived
pub fn should_notify(action: &mostro_core::prelude::Action) -> bool {
    use mostro_core::prelude::Action as A;
    let settings = MOSTRO_SETTINGS.peek();

    let is_trade = matches!(
        action,
        A::PayInvoice
            | A::PayBondInvoice
            | A::AddBondInvoice
            | A::AddInvoice
            | A::FiatSentOk
            | A::Released
            | A::Canceled
            | A::HoldInvoicePaymentSettled
            | A::PurchaseCompleted
            | A::PaymentFailed
            | A::BuyerTookOrder
            | A::InvoiceUpdated
            | A::HoldInvoicePaymentAccepted
            | A::HoldInvoicePaymentCanceled
            | A::WaitingSellerToPay
            | A::WaitingBuyerInvoice
            | A::BondSlashed
            | A::BondInvoiceAccepted
            | A::BondPayoutCompleted
            | A::PayerDeclared
            | A::PaymentHistory
            | A::CashuEscrowLocked
            | A::CashuPmSignature
    );
    if is_trade {
        return settings.notify_trade_updates;
    }

    let is_dispute = matches!(
        action,
        A::DisputeInitiatedByYou
            | A::DisputeInitiatedByPeer
            | A::AdminTookDispute
            | A::AdminCanceled
            | A::AdminSettled
            | A::CooperativeCancelInitiatedByYou
            | A::CooperativeCancelInitiatedByPeer
            | A::CooperativeCancelAccepted
    );
    if is_dispute {
        return settings.notify_dispute_updates;
    }

    let is_chat = matches!(action, A::SendDm | A::TradePubkey);
    if is_chat {
        return settings.notify_chat_messages;
    }

    // Rate and other informational actions: always notify (they're rare).
    true
}

/// Active Scruple Electrum JSON-RPC URL (custom setting or default `https://electrum.scruple.money/`).
pub fn effective_scruple_electrum_url() -> String {
    MOSTRO_SETTINGS
        .read()
        .scruple_electrum_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(nostrblue_mostro::scruple::DEFAULT_SCRUPLE_ELECTRUM_URL)
        .to_string()
}

/// Active Scruple block explorer base URL (custom setting or default `https://explorer.scruple.money`).
pub fn effective_scruple_explorer_url() -> String {
    MOSTRO_SETTINGS
        .read()
        .scruple_explorer_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(nostrblue_mostro::scruple::DEFAULT_SCRUPLE_EXPLORER_URL)
        .to_string()
}

/// Recommended Scruple L1 confirmations before releasing BTC (clamped to `>= 1`).
pub fn scruple_required_confs() -> u32 {
    MOSTRO_SETTINGS.read().scruple_required_confs.max(1)
}

/// Optional default Scruple Bech32m receive address configured by the user.
pub fn scruple_default_address() -> Option<String> {
    MOSTRO_SETTINGS
        .read()
        .scruple_default_address
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_defaults() {
        let s = MostroSettings::default();
        assert_eq!(s.version, SETTINGS_VERSION);
        assert!(s.notify_trade_updates);
        assert!(s.notify_chat_messages);
        assert!(!s.notify_sound);
        assert_eq!(s.trade_history_expiration_days, DEFAULT_TRADE_HISTORY_DAYS);
    }

    #[test]
    fn test_serde_roundtrip() {
        let s = MostroSettings {
            version: SETTINGS_VERSION,
            default_fiat_code: Some("EUR".to_string()),
            default_ln_address: Some("me@walletofsatoshi.com".to_string()),
            notify_trade_updates: false,
            notify_chat_messages: true,
            notify_dispute_updates: true,
            notify_sound: true,
            notify_vibration: false,
            hide_notification_previews: true,
            trade_history_expiration_days: 90,
            push_server_url: Some("https://push.example.com".to_string()),
            scruple_electrum_url: Some("https://electrum.scruple.money".to_string()),
            scruple_explorer_url: Some("https://explorer.scruple.money".to_string()),
            scruple_required_confs: 6,
            scruple_default_address: None,
            blossom_servers: vec!["https://cdn.hzrd149.com".to_string()],
            blossom_fallback_social: true,
        };
        let json = serde_json::to_string(&s).unwrap();
        let parsed: MostroSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, s);
    }

    #[test]
    fn test_serde_backward_compat_missing_fields() {
        // Simulates loading from an older version that didn't have all fields.
        let legacy_json = r#"{"version":1,"default_fiat_code":"USD"}"#;
        let parsed: MostroSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.default_fiat_code.as_deref(), Some("USD"));
        assert!(parsed.notify_trade_updates, "missing bool field defaults via serde");
        assert_eq!(parsed.trade_history_expiration_days, DEFAULT_TRADE_HISTORY_DAYS);
    }

    #[test]
    fn test_default_fiat_fallback() {
        // Can't easily read the GlobalSignal from tests (needs Dioxus
        // runtime). Verify the logic directly: None → "USD".
        let s = MostroSettings::default();
        let fallback = s.default_fiat_code.clone().unwrap_or_else(|| "USD".to_string());
        assert_eq!(fallback, "USD");

        let s2 = MostroSettings {
            default_fiat_code: Some("EUR".to_string()),
            ..MostroSettings::default()
        };
        let fallback2 = s2.default_fiat_code.clone().unwrap_or_else(|| "USD".to_string());
        assert_eq!(fallback2, "EUR");
    }
}
