//! Cross-platform push notification coordinator supporting all three protocols:
//!
//! 1. **NIP-XX Control (`kinds 3079`, `3080`, `3083`)**: NIP-44 encrypted
//!    registration, deregistration, and preference control events targeting a
//!    user-configured push server pubkey with `< 7d` validity windows.
//! 2. **HTTP Push Relay (`kind 22242` → `p`-tag-stripped `kind 1059`)**:
//!    Signed `kind 22242` HTTPS POST registration (normalizing UnifiedPush
//!    endpoints by stripping `?up=1`) and privacy-preserving wake payload
//!    decryption that probes **local & external signers BEFORE remote bunkers**
//!    so background silent wakes never trigger a remote-signer prompt storm.
//! 3. **Marmot MIP-05 `marmot-push-v2` (`kind 446` wrapped in `kind 1059`)**:
//!    Anonymous, non-NIP-42 ephemeral trigger publishing to `relay_hint` +
//!    the push server's `kind 10050` inbox relays (FOSS, Web, Desktop, and
//!    Play Store all participate in `447–449` gossip and emit `446` triggers
//!    with zero GMS dependency).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use dioxus::prelude::*;
use nostr::event::{Event, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip59::UnwrappedGift;
use nostr_sdk::relay::RelayCapabilities;
use nostrblue_protocol::nips::nip_push::{
    self, KIND_PUSH_DEREGISTER, KIND_PUSH_PREFS, KIND_PUSH_REGISTER, NIP_XX_MAX_WINDOW_SECS,
    NipXxDeregisterPayload, NipXxPrefsPayload, NipXxRegisterPayload,
};

use crate::stores::auth_store;
use crate::stores::nostr_client;
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::relay::nip65;
use crate::stores::signer::{self, BlueSigner, SignerType};
use crate::stores::ui::settings_store::{NotificationPreferences, PushPreferences};

const STORAGE_KEY_PUSH_DEVICE_ENDPOINT: &str = "nostr_blue_push_device_endpoint";
const STORAGE_KEY_PUSH_DEVICE_TOKEN: &str = "nostr_blue_push_device_token";
const STORAGE_KEY_PUSH_PENDING_SYNC: &str = "nostr_blue_push_pending_sync";

/// Default NIP-XX registration validity window (6 days, strictly `< 7d`).
pub const DEFAULT_NIP_XX_TTL_SECS: u64 = 6 * 86_400;

/// Platform-specific push delivery transport active in this build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushTransportKind {
    /// FOSS Android APK (`mobile` flavor): UnifiedPush distributor, zero GMS.
    #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
    UnifiedPush,
    /// Google Play AAB (`playstore` flavor): silent-wake-only FCM bridge.
    #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
    FcmSilentWake,
    /// Desktop & Web: relay-driven notifications + MIP-05 `446` trigger sender.
    #[cfg(not(feature = "mobile_platform"))]
    RelayAndTriggerSender,
}

impl PushTransportKind {
    pub const fn current() -> Self {
        #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
        {
            Self::FcmSilentWake
        }
        #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
        {
            Self::UnifiedPush
        }
        #[cfg(not(feature = "mobile_platform"))]
        {
            Self::RelayAndTriggerSender
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
            Self::UnifiedPush => "UnifiedPush (FOSS)",
            #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
            Self::FcmSilentWake => "FCM Silent Wake (Play)",
            #[cfg(not(feature = "mobile_platform"))]
            Self::RelayAndTriggerSender => "Relay Sync · MIP-05 Sender",
        }
    }

    pub const fn wire_platform_name(self) -> &'static str {
        match self {
            #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
            Self::UnifiedPush => "unifiedpush",
            #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
            Self::FcmSilentWake => "fcm",
            #[cfg(not(feature = "mobile_platform"))]
            Self::RelayAndTriggerSender => "webpush",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            #[cfg(all(feature = "mobile_platform", not(feature = "play_services")))]
            Self::UnifiedPush => {
                "FOSS Android uses UnifiedPush distributors (zero Google Play Services) plus local background relay sync."
            }
            #[cfg(all(feature = "mobile_platform", feature = "play_services"))]
            Self::FcmSilentWake => {
                "Google Play Android uses silent-wake-only FCM (no plaintext previews sent through FCM) plus local catch-up."
            }
            #[cfg(not(feature = "mobile_platform"))]
            Self::RelayAndTriggerSender => {
                "Desktop and Web sync NIP-XX/HTTP push settings and emit anonymous MIP-05 marmot-push-v2 wake triggers for mobile peers."
            }
        }
    }
}

/// Reactive runtime status for push registration sync attempts.
/// Registered for logout cleanup in `account_reset.rs` (`CLEARED_AT_LOGOUT`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushRuntimeStatus {
    pub syncing: bool,
    pub last_sync_secs: Option<u64>,
    pub last_summary: Option<String>,
    pub last_error: Option<String>,
    pub pending_registration_sync: bool,
}

/// Global reactive push sync status (zero map/LRU fields).
pub static PUSH_RUNTIME_STATUS: GlobalSignal<PushRuntimeStatus> =
    Signal::global(PushRuntimeStatus::default);

/// Load the device-local push endpoint (e.g. normalized UnifiedPush URL) from storage.
pub fn load_device_push_endpoint() -> Option<String> {
    crate::platform::storage::get_string(STORAGE_KEY_PUSH_DEVICE_ENDPOINT)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Persist (or clear) the device-local push endpoint in storage after stripping `?up=1`.
pub fn save_device_push_endpoint(raw_endpoint: Option<&str>) -> Result<Option<String>, String> {
    match raw_endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(ep) => {
            let normalized = nip_push::normalize_unifiedpush_endpoint(ep)?;
            crate::platform::storage::set(STORAGE_KEY_PUSH_DEVICE_ENDPOINT, &normalized)
                .map_err(|e| format!("Failed saving device push endpoint: {e}"))?;
            Ok(Some(normalized))
        }
        None => {
            let _ = crate::platform::storage::delete(STORAGE_KEY_PUSH_DEVICE_ENDPOINT);
            Ok(None)
        }
    }
}

/// Load the device-local push token (e.g. FCM registration token) from storage.
pub fn load_device_push_token() -> Option<String> {
    crate::platform::storage::get_string(STORAGE_KEY_PUSH_DEVICE_TOKEN)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Persist (or clear) the device-local push token in storage.
pub fn save_device_push_token(raw_token: Option<&str>) -> Result<Option<String>, String> {
    match raw_token.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tok) => {
            if tok.chars().any(|c| c.is_control()) {
                return Err("Device push token must not contain control characters".to_string());
            }
            crate::platform::storage::set(STORAGE_KEY_PUSH_DEVICE_TOKEN, &tok.to_string())
                .map_err(|e| format!("Failed saving device push token: {e}"))?;
            Ok(Some(tok.to_string()))
        }
        None => {
            let _ = crate::platform::storage::delete(STORAGE_KEY_PUSH_DEVICE_TOKEN);
            Ok(None)
        }
    }
}

/// Derive the list of Nostr event kinds enabled for push wakeups from user preferences.
pub fn active_push_kinds(notif_prefs: &NotificationPreferences) -> Vec<u16> {
    let mut kinds = Vec::new();
    if notif_prefs.alert_dms {
        kinds.push(1059);
        kinds.push(445);
    }
    if notif_prefs.alert_replies || notif_prefs.alert_mentions {
        kinds.push(1);
        kinds.push(1111);
    }
    if notif_prefs.alert_zaps {
        kinds.push(9735);
    }
    if notif_prefs.alert_reposts {
        kinds.push(6);
        kinds.push(16);
    }
    if notif_prefs.alert_reactions {
        kinds.push(7);
    }
    if kinds.is_empty() {
        kinds.push(1059);
    }
    kinds
}

// ---------------------------------------------------------------------------
// Signer probe ordering for incoming p-tag-stripped kind 1059 wakes
// ---------------------------------------------------------------------------

/// Strict probing priority for decrypting incoming `p`-tag-stripped `kind 1059`
/// push payloads: local in-memory keys first, then local external device
/// signers (NIP-07 / NIP-55), and ONLY lastly remote NIP-46 bunkers so
/// background silent wakes never trigger a remote-signer prompt storm.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SignerProbeTier {
    LocalKeys = 0,
    ExternalDevice = 1,
    RemoteBunker = 2,
}

/// Classify a [`SignerType`] into its background wake probe tier.
#[allow(dead_code)]
pub fn classify_signer_probe_tier(signer: &SignerType) -> SignerProbeTier {
    match signer {
        SignerType::Keys(_) => SignerProbeTier::LocalKeys,
        #[cfg(target_family = "wasm")]
        SignerType::BrowserExtension(_) => SignerProbeTier::ExternalDevice,
        #[cfg(feature = "mobile_platform")]
        SignerType::AndroidSigner(_) => SignerProbeTier::ExternalDevice,
        SignerType::NostrConnect(_) => SignerProbeTier::RemoteBunker,
    }
}

/// Stable-sort signer candidates so `LocalKeys` and `ExternalDevice` are always
/// probed strictly before `RemoteBunker`.
#[allow(dead_code)]
pub fn order_signer_candidates<T>(candidates: &mut [(SignerProbeTier, T)]) {
    candidates.sort_by_key(|(tier, _)| *tier);
}

/// Parse a `p`-tag-stripped `kind 1059` push gift wrap and attempt decryption
/// across `candidates` ordered strictly as `LocalKeys` → `ExternalDevice` →
/// `RemoteBunker`.
///
/// When `allow_remote_bunker_fallback` is `false` (the default for silent
/// background wakes), `RemoteBunker` signers are skipped to avoid triggering
/// remote NIP-46 signer storms while the device is asleep.
#[allow(dead_code)]
pub async fn decrypt_stripped_push_gift_wrap_with_candidates(
    raw_json: &str,
    mut candidates: Vec<(SignerProbeTier, Arc<dyn BlueSigner>)>,
    allow_remote_bunker_fallback: bool,
) -> Result<UnwrappedGift, String> {
    let gift_wrap = nip_push::parse_stripped_push_gift_wrap(raw_json)?;
    order_signer_candidates(&mut candidates);

    let mut last_err = String::from("No eligible signer available to decrypt push gift wrap");
    for (tier, candidate) in candidates {
        if tier == SignerProbeTier::RemoteBunker && !allow_remote_bunker_fallback {
            log::debug!("Skipping remote NIP-46 bunker during background push wake decrypt");
            continue;
        }
        let is_local = tier == SignerProbeTier::LocalKeys;
        match signer::unwrap_gift_wrap_typed(candidate.as_ref(), &gift_wrap, is_local).await {
            Ok(unwrapped) => return Ok(unwrapped),
            Err(err) => {
                last_err = err.to_string();
            }
        }
    }
    Err(last_err)
}

/// Decrypt an incoming HTTP Push Relay `p`-tag-stripped `kind 1059` wake
/// payload using available local/external signers before considering any remote
/// NIP-46 bunker.
#[allow(dead_code)]
pub async fn decrypt_incoming_push_gift_wrap(
    raw_json: &str,
    allow_remote_bunker_fallback: bool,
) -> Result<UnwrappedGift, String> {
    let mut candidates: Vec<(SignerProbeTier, Arc<dyn BlueSigner>)> = Vec::new();
    let mut has_local_keys = false;
    if let Some(keys) = auth_store::get_keys() {
        has_local_keys = true;
        candidates.push((SignerProbeTier::LocalKeys, Arc::new(keys)));
    }
    if let Some(active) = signer::get_signer() {
        let tier = classify_signer_probe_tier(&active);
        if !(tier == SignerProbeTier::LocalKeys && has_local_keys) {
            candidates.push((tier, active.as_nostr_signer()));
        }
    }
    decrypt_stripped_push_gift_wrap_with_candidates(
        raw_json,
        candidates,
        allow_remote_bunker_fallback,
    )
    .await
}

// ---------------------------------------------------------------------------
// Protocol 1: NIP-XX Control (kinds 3079, 3080, 3083)
// ---------------------------------------------------------------------------

fn active_user_read_relays() -> Vec<String> {
    let Some(meta) = nip65::USER_RELAY_METADATA.peek().clone() else {
        return nip65::default_relays()
            .into_iter()
            .filter(|r| r.read)
            .map(|r| r.url)
            .collect();
    };
    let mut out: Vec<String> = meta
        .relays
        .into_iter()
        .filter(|r| r.read)
        .filter_map(|r| nip_push::validate_push_relay_url(&r.url).ok())
        .collect();
    for dm_relay in meta.dm_relays {
        if let Ok(clean) = nip_push::validate_push_relay_url(&dm_relay)
            && !out.contains(&clean)
        {
            out.push(clean);
        }
    }
    out
}

fn require_active_signer() -> Result<Arc<dyn BlueSigner>, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with an active signer to manage push registrations".to_string());
    }
    signer::get_signer()
        .map(|s| s.as_nostr_signer())
        .ok_or_else(|| "Active signer unavailable".to_string())
}

/// Publish a NIP-44 encrypted NIP-XX registration event (`kind 3079`) targeting
/// `prefs.nip_xx_server_pubkey` with a `< 7d` validity window.
pub async fn publish_nip_xx_register(
    prefs: &PushPreferences,
    endpoint: &str,
    device_token: Option<String>,
    kinds: Vec<u16>,
    ttl_secs: u64,
) -> Result<String, String> {
    let server_pk_raw = prefs
        .nip_xx_server_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "NIP-XX push server pubkey is not configured".to_string())?;
    let server_pk = PublicKey::parse(server_pk_raw)
        .map_err(|e| format!("Invalid NIP-XX push server pubkey: {e}"))?;

    let active_signer = require_active_signer()?;
    let now = crate::platform::timestamp::now_secs();
    let bounded_ttl = ttl_secs.clamp(60, NIP_XX_MAX_WINDOW_SECS - 60);
    let expires_at = now.saturating_add(bounded_ttl);

    let payload = NipXxRegisterPayload {
        endpoint: endpoint.to_string(),
        token: device_token,
        platform: PushTransportKind::current().wire_platform_name().to_string(),
        relays: active_user_read_relays(),
        kinds,
        expires_at,
    };
    let plaintext = nip_push::serialize_nip_xx_register_payload(&payload, now)?;
    let ciphertext = active_signer
        .nip44_encrypt(&server_pk, &plaintext)
        .await
        .map_err(|e| format!("NIP-44 encryption failed for kind 3079: {e}"))?;
    let builder = nip_push::build_nip_xx_control_event_builder(
        KIND_PUSH_REGISTER,
        server_pk,
        ciphertext,
        now,
        expires_at,
    )?;

    let mut extra_relays = Vec::new();
    if let Some(relay_url) = prefs
        .nip_xx_relay_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_relays.push(nip_push::validate_push_relay_url(relay_url)?);
    }

    let event = publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Other("push_register".to_string()),
        &extra_relays,
    )
    .await?;
    Ok(event.id.to_hex())
}

/// Publish a NIP-44 encrypted NIP-XX deregistration event (`kind 3080`).
pub async fn publish_nip_xx_deregister(
    prefs: &PushPreferences,
    endpoint: Option<String>,
    device_token: Option<String>,
) -> Result<String, String> {
    let server_pk_raw = prefs
        .nip_xx_server_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "NIP-XX push server pubkey is not configured".to_string())?;
    let server_pk = PublicKey::parse(server_pk_raw)
        .map_err(|e| format!("Invalid NIP-XX push server pubkey: {e}"))?;

    let active_signer = require_active_signer()?;
    let now = crate::platform::timestamp::now_secs();
    let expires_at = now.saturating_add(DEFAULT_NIP_XX_TTL_SECS);

    let payload = NipXxDeregisterPayload {
        endpoint,
        token: device_token,
        platform: Some(PushTransportKind::current().wire_platform_name().to_string()),
        expires_at,
    };
    let plaintext = nip_push::serialize_nip_xx_deregister_payload(&payload, now)?;
    let ciphertext = active_signer
        .nip44_encrypt(&server_pk, &plaintext)
        .await
        .map_err(|e| format!("NIP-44 encryption failed for kind 3080: {e}"))?;
    let builder = nip_push::build_nip_xx_control_event_builder(
        KIND_PUSH_DEREGISTER,
        server_pk,
        ciphertext,
        now,
        expires_at,
    )?;

    let mut extra_relays = Vec::new();
    if let Some(relay_url) = prefs
        .nip_xx_relay_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_relays.push(nip_push::validate_push_relay_url(relay_url)?);
    }

    let event = publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Other("push_deregister".to_string()),
        &extra_relays,
    )
    .await?;
    Ok(event.id.to_hex())
}

/// Publish a NIP-44 encrypted NIP-XX preference update event (`kind 3083`).
pub async fn publish_nip_xx_prefs(
    prefs: &PushPreferences,
    notif_prefs: &NotificationPreferences,
    muted_pubkeys: Vec<String>,
) -> Result<String, String> {
    let server_pk_raw = prefs
        .nip_xx_server_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "NIP-XX push server pubkey is not configured".to_string())?;
    let server_pk = PublicKey::parse(server_pk_raw)
        .map_err(|e| format!("Invalid NIP-XX push server pubkey: {e}"))?;

    let active_signer = require_active_signer()?;
    let now = crate::platform::timestamp::now_secs();
    let expires_at = now.saturating_add(DEFAULT_NIP_XX_TTL_SECS);

    let payload = NipXxPrefsPayload {
        enabled: prefs.enabled,
        kinds: active_push_kinds(notif_prefs),
        muted_pubkeys,
        quiet_hours_start: notif_prefs
            .quiet_hours_enabled
            .then_some(notif_prefs.quiet_hours_start),
        quiet_hours_end: notif_prefs
            .quiet_hours_enabled
            .then_some(notif_prefs.quiet_hours_end),
        expires_at,
    };
    let plaintext = nip_push::serialize_nip_xx_prefs_payload(&payload, now)?;
    let ciphertext = active_signer
        .nip44_encrypt(&server_pk, &plaintext)
        .await
        .map_err(|e| format!("NIP-44 encryption failed for kind 3083: {e}"))?;
    let builder = nip_push::build_nip_xx_control_event_builder(
        KIND_PUSH_PREFS,
        server_pk,
        ciphertext,
        now,
        expires_at,
    )?;

    let mut extra_relays = Vec::new();
    if let Some(relay_url) = prefs
        .nip_xx_relay_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_relays.push(nip_push::validate_push_relay_url(relay_url)?);
    }

    let event = publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Other("push_prefs".to_string()),
        &extra_relays,
    )
    .await?;
    Ok(event.id.to_hex())
}

// ---------------------------------------------------------------------------
// Protocol 2: HTTP Push Relay POST with signed kind 22242
// ---------------------------------------------------------------------------

/// Register this device against an HTTP Push Relay (`https://...`) by signing a
/// `kind 22242` auth/registration event and POSTing it via `platform::http`.
pub async fn register_http_push_relay(
    relay_url: &str,
    endpoint: &str,
    device_token: &str,
    kinds: &[u16],
) -> Result<String, String> {
    let validated_url = nip_push::validate_push_https_url(relay_url)?;
    let _ = require_active_signer()?;
    let now = crate::platform::timestamp::now_secs();
    let builder = nip_push::build_http_push_register_event_builder(
        &validated_url,
        endpoint,
        device_token,
        kinds,
        now,
    )?;
    let signed = publish_queue::signing::sign_event_builder(builder).await?;
    let event_json = signed.as_json();
    let auth_header = format!("Nostr {}", BASE64_STANDARD.encode(event_json.as_bytes()));

    let http = crate::platform::http::http_client()?;
    let resp = http
        .post(&validated_url)
        .header("Authorization", auth_header)
        .header("Content-Type", "application/json")
        .body(event_json)
        .send()
        .await
        .map_err(|e| format!("HTTP Push Relay request failed: {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet = body.trim().chars().take(160).collect::<String>();
        return Err(format!(
            "HTTP Push Relay rejected registration ({status}): {snippet}"
        ));
    }
    Ok(signed.id.to_hex())
}

// ---------------------------------------------------------------------------
// Protocol 3: MIP-05 marmot-push-v2 anonymous kind-446 trigger publishing
// ---------------------------------------------------------------------------

/// Outcome report from publishing anonymous MIP-05 `kind 446` trigger wraps.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mip05TriggerPublishReport {
    pub target_relays: Vec<String>,
    pub wraps_attempted: usize,
    pub wraps_accepted: usize,
}

/// Merge and deduplicate `relay_hint` with a push server's `kind 10050` inbox
/// relays, discarding invalid or non-public/non-`wss://` URLs.
#[allow(dead_code)]
pub fn merge_trigger_relay_targets(
    relay_hint: Option<&str>,
    server_inbox_relays: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |raw: &str| {
        if let Ok(clean) = nip_push::validate_push_relay_url(raw) {
            let trimmed = clean.trim_end_matches('/').to_string();
            if !out
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&trimmed))
            {
                out.push(trimmed);
            }
        }
    };
    if let Some(hint) = relay_hint {
        push_unique(hint);
    }
    for url in server_inbox_relays {
        push_unique(url);
    }
    out
}

/// Resolve target relays for MIP-05 `kind 446` triggers: user/token
/// `relay_hint` unioned with the push server's `kind 10050` inbox relays
/// queried from DISCOVERY indexers.
#[allow(dead_code)]
pub async fn resolve_mip05_trigger_relays(
    server_pubkey: PublicKey,
    relay_hint: Option<&str>,
) -> Vec<String> {
    let mut inbox_relays = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        let filter = Filter::new()
            .author(server_pubkey)
            .kind(Kind::from(10050))
            .limit(5);
        if let Ok(events) =
            nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(4)).await
            && let Some(newest) = events
                .into_iter()
                .filter(|ev| ev.kind == Kind::from(10050) && ev.verify().is_ok())
                .max_by_key(|ev| (ev.created_at.as_secs(), ev.id))
        {
            inbox_relays = nip65::parse_dm_relay_list(&newest);
        }
    }
    merge_trigger_relay_targets(relay_hint, &inbox_relays)
}

/// Publish pre-built anonymous MIP-05 `kind 446` trigger gift wraps (`kind 1059`)
/// over a throwaway **non-NIP-42** ephemeral client (`keys = None`) to
/// `relay_hint ∪ server_kind_10050` so neither the user's pubkey nor any main
/// pool session is exposed to the push server's relays.
///
/// Works identically across FOSS Android, Play Store Android, Desktop, and Web
/// with zero GMS dependencies.
#[allow(dead_code)]
pub async fn publish_mip05_trigger_gift_wraps(
    server_pubkey_hex: &str,
    relay_hint: Option<&str>,
    trigger_wraps: &[Event],
) -> Result<Mip05TriggerPublishReport, String> {
    if trigger_wraps.is_empty() {
        return Ok(Mip05TriggerPublishReport::default());
    }
    let server_pubkey = PublicKey::parse(server_pubkey_hex.trim())
        .map_err(|e| format!("Invalid MIP-05 push server pubkey: {e}"))?;
    for wrap in trigger_wraps {
        if wrap.kind != Kind::GiftWrap {
            return Err(format!(
                "MIP-05 trigger wrapper must be kind 1059, got {}",
                wrap.kind.as_u16()
            ));
        }
        wrap.verify()
            .map_err(|e| format!("Invalid MIP-05 trigger gift wrap signature: {e}"))?;
    }

    let target_relays = resolve_mip05_trigger_relays(server_pubkey, relay_hint).await;
    if target_relays.is_empty() {
        return Err(
            "No reachable public wss:// relays found for MIP-05 push server (missing relay_hint and kind 10050)"
                .to_string(),
        );
    }

    // Explicitly pass `None` for keys so `ephemeral_client` attaches ZERO NIP-42
    // authenticator and relays never learn the sender's Nostr identity.
    let ephemeral =
        nostr_client::ephemeral::ephemeral_client(None, &target_relays, RelayCapabilities::WRITE)
            .await
            .map_err(|e| format!("Failed connecting anonymous MIP-05 trigger client: {e}"))?;

    let mut wraps_accepted = 0usize;
    for wrap in trigger_wraps {
        #[allow(clippy::disallowed_methods)]
        // Documented clippy.toml exception: anonymous non-NIP-42 ephemeral_client broadcasting
        // pre-signed throwaway-key NIP-59 kind-1059 trigger wraps without touching main pool or DB.
        match ephemeral
            .send_event(wrap)
            .save_into_database(false)
            .broadcast()
            .await
        {
            Ok(out) if !out.success.is_empty() => {
                wraps_accepted += 1;
            }
            Ok(out) => {
                log::warn!(
                    "MIP-05 trigger wrap {} not accepted by any relay ({:?})",
                    wrap.id,
                    out.failed
                );
            }
            Err(e) => {
                log::warn!("MIP-05 trigger wrap {} broadcast failed: {e}", wrap.id);
            }
        }
    }
    ephemeral.shutdown().await;

    Ok(Mip05TriggerPublishReport {
        target_relays,
        wraps_attempted: trigger_wraps.len(),
        wraps_accepted,
    })
}

// ---------------------------------------------------------------------------
// High-level registration sync & deregistration coordinator
// ---------------------------------------------------------------------------

/// Synchronize active push registrations (HTTP Push Relay `kind 22242` and/or
/// NIP-XX `kind 3079` + `kind 3083`) based on the user's [`PushPreferences`]
/// and device-local endpoint/token.
pub async fn sync_push_registrations(
    prefs: PushPreferences,
    notif_prefs: NotificationPreferences,
) -> Result<String, String> {
    {
        let mut status = PUSH_RUNTIME_STATUS.write();
        status.syncing = true;
        status.last_error = None;
    }

    let endpoint = load_device_push_endpoint();
    let token = load_device_push_token();
    let kinds = active_push_kinds(&notif_prefs);

    let result: Result<String, String> = if !prefs.enabled {
        deregister_push_notifications_inner(&prefs, endpoint, token).await
    } else {
        let mut actions = Vec::new();
        let has_nip_xx = prefs
            .nip_xx_server_pubkey
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_http_relay = prefs
            .http_push_relay_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_marmot = prefs
            .marmot_push_server_pubkey
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        if has_http_relay {
            let relay_url = prefs.http_push_relay_url.as_deref().unwrap_or_default();
            let ep = endpoint.as_deref().ok_or_else(|| {
                "Device push endpoint is required before registering with an HTTP Push Relay"
                    .to_string()
            })?;
            let tok = token.as_deref().unwrap_or_default();
            let ev_id = register_http_push_relay(relay_url, ep, tok, &kinds).await?;
            actions.push(format!("HTTP Push Relay synced ({})", &ev_id[..ev_id.len().min(8)]));
        }

        if has_nip_xx {
            if let Some(ep) = endpoint.as_deref() {
                let reg_id = publish_nip_xx_register(
                    &prefs,
                    ep,
                    token.clone(),
                    kinds.clone(),
                    DEFAULT_NIP_XX_TTL_SECS,
                )
                .await?;
                actions.push(format!("NIP-XX 3079 queued ({})", &reg_id[..reg_id.len().min(8)]));
            }
            let pref_id = publish_nip_xx_prefs(&prefs, &notif_prefs, Vec::new()).await?;
            actions.push(format!("NIP-XX 3083 queued ({})", &pref_id[..pref_id.len().min(8)]));
        }

        if has_marmot {
            if let Some(pk) = prefs.marmot_push_server_pubkey.as_deref() {
                PublicKey::parse(pk.trim())
                    .map_err(|e| format!("Invalid MIP-05 push server pubkey: {e}"))?;
            }
            if let Some(hint) = prefs
                .marmot_push_relay_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                nip_push::validate_push_relay_url(hint)?;
            }
            actions.push("MIP-05 Marmot v2 config verified".to_string());
        }

        if actions.is_empty() {
            Err("Configure an HTTP Push Relay, NIP-XX server, or Marmot MIP-05 server first".to_string())
        } else {
            let _ = crate::platform::storage::set(STORAGE_KEY_PUSH_PENDING_SYNC, &false);
            Ok(actions.join(" · "))
        }
    };

    let now = crate::platform::timestamp::now_secs();
    {
        let mut status = PUSH_RUNTIME_STATUS.write();
        status.syncing = false;
        match &result {
            Ok(summary) => {
                status.last_sync_secs = Some(now);
                status.last_summary = Some(summary.clone());
                status.last_error = None;
                status.pending_registration_sync = false;
            }
            Err(err) => {
                status.last_error = Some(err.clone());
            }
        }
    }
    result
}

async fn deregister_push_notifications_inner(
    prefs: &PushPreferences,
    endpoint: Option<String>,
    token: Option<String>,
) -> Result<String, String> {
    if prefs
        .nip_xx_server_pubkey
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        && (endpoint.is_some() || token.is_some())
    {
        let id = publish_nip_xx_deregister(prefs, endpoint, token).await?;
        let _ = crate::platform::storage::set(STORAGE_KEY_PUSH_PENDING_SYNC, &false);
        Ok(format!("NIP-XX 3080 deregister queued ({})", &id[..id.len().min(8)]))
    } else {
        Ok("Push registration disabled locally".to_string())
    }
}

/// Publish deregistration for the active device when disabling push or signing out.
pub async fn deregister_push_notifications(prefs: PushPreferences) -> Result<String, String> {
    let endpoint = load_device_push_endpoint();
    let token = load_device_push_token();
    let res = deregister_push_notifications_inner(&prefs, endpoint, token).await;
    let now = crate::platform::timestamp::now_secs();
    let mut status = PUSH_RUNTIME_STATUS.write();
    match &res {
        Ok(summary) => {
            status.last_sync_secs = Some(now);
            status.last_summary = Some(summary.clone());
            status.last_error = None;
            status.pending_registration_sync = false;
        }
        Err(err) => {
            status.last_error = Some(err.clone());
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Tag, UnsignedEvent};
    use nostr::key::Keys;
    use nostr::nips::nip44::{self, Version as Nip44Version};
    use nostr::types::Timestamp;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSigner {
        keys: Keys,
        decrypt_calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl BlueSigner for CountingSigner {
        async fn get_public_key(&self) -> Result<PublicKey, String> {
            Ok(self.keys.public_key())
        }
        async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event, String> {
            nostr::event::SignEvent::sign_event(&self.keys, unsigned).map_err(|e| e.to_string())
        }
        async fn nip44_encrypt(&self, key: &PublicKey, plaintext: &str) -> Result<String, String> {
            nip44::encrypt(self.keys.secret_key(), key, plaintext, Nip44Version::V2)
                .map_err(|e| e.to_string())
        }
        async fn nip44_decrypt(&self, key: &PublicKey, payload: &str) -> Result<String, String> {
            self.decrypt_calls.fetch_add(1, Ordering::SeqCst);
            nip44::decrypt(self.keys.secret_key(), key, payload).map_err(|e| e.to_string())
        }
        async fn nip04_decrypt(&self, _key: &PublicKey, _payload: &str) -> Result<String, String> {
            Err("unsupported".to_string())
        }
    }

    fn make_stripped_gift_wrap(sender: &Keys, receiver: &Keys, text: &str) -> String {
        let now = 1_770_000_000u64;
        let rumor = EventBuilder::new(Kind::PrivateDirectMessage, text)
            .tag(Tag::public_key(receiver.public_key()))
            .custom_created_at(Timestamp::from(now))
            .finalize_unsigned(sender.public_key());
        let encrypted_rumor = nip44::encrypt(
            sender.secret_key(),
            &receiver.public_key(),
            serde_json::to_string(&rumor).unwrap(),
            Nip44Version::V2,
        )
        .unwrap();
        let seal = EventBuilder::new(Kind::Seal, encrypted_rumor)
            .custom_created_at(Timestamp::from(now))
            .finalize(sender)
            .unwrap();
        let ephemeral = Keys::generate();
        let encrypted_seal = nip44::encrypt(
            ephemeral.secret_key(),
            &receiver.public_key(),
            seal.as_json(),
            Nip44Version::V2,
        )
        .unwrap();
        // Zero `p` tags: distributor-stripped privacy payload.
        let wrap = EventBuilder::new(Kind::GiftWrap, encrypted_seal)
            .custom_created_at(Timestamp::from(now))
            .finalize(&ephemeral)
            .unwrap();
        assert!(wrap.tags.is_empty());
        wrap.as_json()
    }

    #[tokio::test]
    async fn stripped_push_decrypt_probes_local_and_external_before_remote_bunker() {
        let sender = Keys::generate();
        let local_keys = Keys::generate();
        let remote_keys = Keys::generate();
        let payload_json = make_stripped_gift_wrap(&sender, &local_keys, "silent wake dm");

        let remote_calls = Arc::new(AtomicUsize::new(0));
        let local_calls = Arc::new(AtomicUsize::new(0));

        // Intentionally pass RemoteBunker FIRST in input Vec to prove tier sorting runs.
        let candidates: Vec<(SignerProbeTier, Arc<dyn BlueSigner>)> = vec![
            (
                SignerProbeTier::RemoteBunker,
                Arc::new(CountingSigner {
                    keys: remote_keys.clone(),
                    decrypt_calls: remote_calls.clone(),
                }),
            ),
            (
                SignerProbeTier::LocalKeys,
                Arc::new(CountingSigner {
                    keys: local_keys.clone(),
                    decrypt_calls: local_calls.clone(),
                }),
            ),
        ];

        let unwrapped = decrypt_stripped_push_gift_wrap_with_candidates(
            &payload_json,
            candidates,
            true,
        )
        .await
        .expect("local keys must decrypt without hitting remote bunker");
        assert_eq!(unwrapped.rumor.content, "silent wake dm");
        assert!(local_calls.load(Ordering::SeqCst) > 0);
        assert_eq!(
            remote_calls.load(Ordering::SeqCst),
            0,
            "remote bunker must never be probed when local signer succeeds"
        );

        // When payload belongs to remote bunker but background wake disallows bunker fallback,
        // remote bunker MUST NOT be called (avoids background remote signer storm).
        let remote_payload = make_stripped_gift_wrap(&sender, &remote_keys, "remote dm");
        let remote_calls_bg = Arc::new(AtomicUsize::new(0));
        let bg_candidates: Vec<(SignerProbeTier, Arc<dyn BlueSigner>)> = vec![
            (
                SignerProbeTier::LocalKeys,
                Arc::new(CountingSigner {
                    keys: local_keys,
                    decrypt_calls: Arc::new(AtomicUsize::new(0)),
                }),
            ),
            (
                SignerProbeTier::RemoteBunker,
                Arc::new(CountingSigner {
                    keys: remote_keys,
                    decrypt_calls: remote_calls_bg.clone(),
                }),
            ),
        ];
        assert!(
            decrypt_stripped_push_gift_wrap_with_candidates(
                &remote_payload,
                bg_candidates,
                false,
            )
            .await
            .is_err()
        );
        assert_eq!(
            remote_calls_bg.load(Ordering::SeqCst),
            0,
            "remote bunker must not be called when allow_remote_bunker_fallback is false"
        );
    }

    #[test]
    fn merge_trigger_relay_targets_deduplicates_and_filters_unsafe_urls() {
        let targets = merge_trigger_relay_targets(
            Some("wss://push-hint.example.org/"),
            &[
                "wss://push-hint.example.org".to_string(),
                "wss://inbox.example.org/".to_string(),
                "ws://insecure.example.org".to_string(),
                "wss://127.0.0.1:7777".to_string(),
                "https://not-a-relay.example.org".to_string(),
            ],
        );
        assert_eq!(
            targets,
            vec![
                "wss://push-hint.example.org".to_string(),
                "wss://inbox.example.org".to_string(),
            ]
        );
    }
}
