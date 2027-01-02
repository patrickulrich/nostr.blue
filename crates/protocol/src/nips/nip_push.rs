//! Push notification wire codecs for `nostr.blue`:
//!
//! 1. **NIP-XX Encrypted Control Events (`kinds 3079`, `3080`, `3083`)**:
//!    NIP-44 encrypted registration, deregistration, and push preference updates
//!    addressed to a user-configured push server pubkey, enforcing a strict
//!    `< 7 day` validity window and validated public `https://` / `wss://` URLs.
//! 2. **HTTP Push Relay Registration & Wake Payloads (`kind 22242` → stripped `kind 1059`)**:
//!    - UnifiedPush endpoint normalization (`https://` public host validation +
//!      clean removal of `?up=1` / `&up=1` while preserving all other query params).
//!    - Signed `kind 22242` HTTP push registration payloads.
//!    - Privacy-preserving `p`-tag-stripped `kind 1059` gift-wrap parsing and
//!      outer Schnorr signature verification.

use nostr::event::{Event, EventBuilder, FinalizeEvent, Kind, Tag};
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip44::{self, Version as Nip44Version};
use nostr::types::Timestamp;
use serde::{Deserialize, Serialize};

use crate::validation::{is_public_host, validate_public_outbound_url};

/// NIP-XX push device registration control event kind (NIP-44 encrypted to server).
pub const KIND_PUSH_REGISTER: u16 = 3079;
/// NIP-XX push device deregistration control event kind (NIP-44 encrypted to server).
pub const KIND_PUSH_DEREGISTER: u16 = 3080;
/// NIP-XX push preference update control event kind (NIP-44 encrypted to server).
pub const KIND_PUSH_PREFS: u16 = 3083;

/// Strict upper bound (in seconds) on NIP-XX control event validity windows (`7 days`).
/// Validity durations MUST be strictly less than `NIP_XX_MAX_WINDOW_SECS`.
pub const NIP_XX_MAX_WINDOW_SECS: u64 = 7 * 86_400;

/// Maximum serialized byte size tolerated for an inbound push gift wrap payload.
const MAX_PUSH_GIFT_WRAP_BYTES: usize = 256 * 1024;
/// Maximum raw device token length accepted in push registration payloads.
const MAX_DEVICE_TOKEN_LEN: usize = 4_096;
/// Maximum number of relays allowed in a single NIP-XX registration payload.
const MAX_PUSH_RELAYS: usize = 32;
/// Maximum number of event kinds allowed in a push registration/prefs filter.
const MAX_PUSH_KINDS: usize = 64;
/// Maximum number of muted pubkeys in a NIP-XX preference payload.
const MAX_MUTED_PUBKEYS: usize = 512;

// ---------------------------------------------------------------------------
// URL & validity window validators
// ---------------------------------------------------------------------------

/// Validate a public `https://` URL (rejecting plaintext `http://`, embedded
/// credentials, loopback, RFC 1918 private ranges, link-local, CGNAT, and
/// non-public hostnames).
pub fn validate_push_https_url(raw: &str) -> Result<String, String> {
    let parsed = validate_public_outbound_url(raw, false)?;
    Ok(parsed.to_string())
}

/// Validate a public `wss://` relay URL (rejecting `ws://`, embedded
/// credentials, and non-public hosts).
pub fn validate_push_relay_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Relay URL cannot be empty".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid relay URL: {e}"))?;
    if parsed.scheme() != "wss" {
        return Err(format!(
            "Push relay URL must use wss:// (got {}://)",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Relay URL must not contain embedded credentials".to_string());
    }
    if !is_public_host(&parsed) {
        return Err("Private or local relay addresses are not allowed".to_string());
    }
    Ok(parsed.to_string())
}

/// Validate a public TLS push relay endpoint accepting either `https://` (HTTP
/// push relay registration endpoint) or `wss://` (relay identifier).
pub fn validate_http_push_relay_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Push relay URL cannot be empty".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid push relay URL: {e}"))?;
    if !matches!(parsed.scheme(), "https" | "wss") {
        return Err(format!(
            "Push relay URL must use https:// or wss:// (got {}://)",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Push relay URL must not contain embedded credentials".to_string());
    }
    if !is_public_host(&parsed) {
        return Err("Private or local push relay addresses are not allowed".to_string());
    }
    Ok(parsed.to_string())
}

/// Enforce that `expires_at` is strictly in the future relative to `now_secs`
/// and strictly shorter than [`NIP_XX_MAX_WINDOW_SECS`] (`< 7 days`).
pub fn validate_nip_xx_validity_window(now_secs: u64, expires_at: u64) -> Result<(), String> {
    if expires_at <= now_secs {
        return Err("NIP-XX control event expiration must be in the future".to_string());
    }
    let window = expires_at - now_secs;
    if window >= NIP_XX_MAX_WINDOW_SECS {
        return Err(format!(
            "NIP-XX validity window ({window}s) must be strictly less than 7 days ({NIP_XX_MAX_WINDOW_SECS}s)"
        ));
    }
    Ok(())
}

fn validate_optional_token(token: Option<&str>) -> Result<(), String> {
    if let Some(tok) = token {
        let trimmed = tok.trim();
        if trimmed.len() > MAX_DEVICE_TOKEN_LEN {
            return Err(format!(
                "Device token exceeds maximum length ({MAX_DEVICE_TOKEN_LEN} bytes)"
            ));
        }
        if trimmed.chars().any(|c| c.is_control()) {
            return Err("Device token must not contain control characters".to_string());
        }
    }
    Ok(())
}

fn normalize_kinds(kinds: &[u16]) -> Result<Vec<u16>, String> {
    if kinds.len() > MAX_PUSH_KINDS {
        return Err(format!(
            "Too many notification kinds ({} > {MAX_PUSH_KINDS})",
            kinds.len()
        ));
    }
    let mut out = Vec::with_capacity(kinds.len());
    for &k in kinds {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Protocol 1: NIP-XX Encrypted Control Events (kinds 3079, 3080, 3083)
// ---------------------------------------------------------------------------

/// Decrypted JSON body for a NIP-XX registration event (`kind 3079`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NipXxRegisterPayload {
    /// Push delivery endpoint (`https://...`, e.g. UnifiedPush distributor URL
    /// or push gateway callback URL).
    pub endpoint: String,
    /// Optional platform push token (e.g. FCM registration token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Delivery transport label (`"unifiedpush"`, `"fcm"`, `"webpush"`, etc.).
    pub platform: String,
    /// Relays (`wss://...`) the push server should monitor for this account.
    #[serde(default)]
    pub relays: Vec<String>,
    /// Event kinds the push server should wake this device for.
    #[serde(default)]
    pub kinds: Vec<u16>,
    /// Unix timestamp (seconds) when this registration expires (`< 7 days`).
    pub expires_at: u64,
}

impl NipXxRegisterPayload {
    /// Validate URLs, platform label, token hygiene, and `< 7d` window.
    pub fn validate(&self, now_secs: u64) -> Result<(), String> {
        validate_nip_xx_validity_window(now_secs, self.expires_at)?;
        let _ = normalize_unifiedpush_endpoint(&self.endpoint)?;
        validate_optional_token(self.token.as_deref())?;
        let plat = self.platform.trim();
        if plat.is_empty() || plat.len() > 32 || !plat.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("Invalid push platform identifier".to_string());
        }
        if self.relays.len() > MAX_PUSH_RELAYS {
            return Err(format!(
                "Too many push relays ({} > {MAX_PUSH_RELAYS})",
                self.relays.len()
            ));
        }
        for relay in &self.relays {
            validate_push_relay_url(relay)?;
        }
        let _ = normalize_kinds(&self.kinds)?;
        Ok(())
    }

    /// Return a normalized copy with cleaned endpoint, trimmed platform, and
    /// deduplicated validated relays/kinds.
    pub fn normalized(&self, now_secs: u64) -> Result<Self, String> {
        self.validate(now_secs)?;
        let endpoint = normalize_unifiedpush_endpoint(&self.endpoint)?;
        let mut relays = Vec::with_capacity(self.relays.len());
        for r in &self.relays {
            let clean = validate_push_relay_url(r)?;
            if !relays.contains(&clean) {
                relays.push(clean);
            }
        }
        let kinds = normalize_kinds(&self.kinds)?;
        Ok(Self {
            endpoint,
            token: self
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            platform: self.platform.trim().to_ascii_lowercase(),
            relays,
            kinds,
            expires_at: self.expires_at,
        })
    }
}

/// Decrypted JSON body for a NIP-XX deregistration event (`kind 3080`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NipXxDeregisterPayload {
    /// Previously registered `https://` endpoint to revoke (if known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Previously registered device token to revoke (if known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Optional transport label (`"unifiedpush"`, `"fcm"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Unix timestamp (seconds) when this control event expires (`< 7 days`).
    pub expires_at: u64,
}

impl NipXxDeregisterPayload {
    /// Validate that at least one target (`endpoint` or `token`) is present and
    /// meets URL/token hygiene and the `< 7d` window.
    pub fn validate(&self, now_secs: u64) -> Result<(), String> {
        validate_nip_xx_validity_window(now_secs, self.expires_at)?;
        let has_endpoint = self
            .endpoint
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_token = self.token.as_deref().is_some_and(|s| !s.trim().is_empty());
        if !has_endpoint && !has_token {
            return Err("Deregistration requires an endpoint or device token".to_string());
        }
        if let Some(ep) = self.endpoint.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = normalize_unifiedpush_endpoint(ep)?;
        }
        validate_optional_token(self.token.as_deref())?;
        if let Some(plat) = self.platform.as_deref().filter(|s| !s.trim().is_empty()) {
            let p = plat.trim();
            if p.len() > 32 || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return Err("Invalid push platform identifier".to_string());
            }
        }
        Ok(())
    }

    pub fn normalized(&self, now_secs: u64) -> Result<Self, String> {
        self.validate(now_secs)?;
        let endpoint = match self.endpoint.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(ep) => Some(normalize_unifiedpush_endpoint(ep)?),
            None => None,
        };
        Ok(Self {
            endpoint,
            token: self
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            platform: self
                .platform
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase),
            expires_at: self.expires_at,
        })
    }
}

/// Decrypted JSON body for a NIP-XX preference update event (`kind 3083`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NipXxPrefsPayload {
    /// Whether push delivery is enabled for this device/account.
    pub enabled: bool,
    /// Event kinds that should wake this device.
    #[serde(default)]
    pub kinds: Vec<u16>,
    /// Hex pubkeys suppressed server-side.
    #[serde(default)]
    pub muted_pubkeys: Vec<String>,
    /// Optional quiet-hours start (0..=23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours_start: Option<u8>,
    /// Optional quiet-hours end (0..=23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours_end: Option<u8>,
    /// Unix timestamp (seconds) when this preference control event expires (`< 7 days`).
    pub expires_at: u64,
}

impl NipXxPrefsPayload {
    pub fn validate(&self, now_secs: u64) -> Result<(), String> {
        validate_nip_xx_validity_window(now_secs, self.expires_at)?;
        let _ = normalize_kinds(&self.kinds)?;
        if self.muted_pubkeys.len() > MAX_MUTED_PUBKEYS {
            return Err(format!(
                "Too many muted pubkeys ({} > {MAX_MUTED_PUBKEYS})",
                self.muted_pubkeys.len()
            ));
        }
        for pk in &self.muted_pubkeys {
            PublicKey::parse(pk.trim())
                .map_err(|e| format!("Invalid muted pubkey '{pk}': {e}"))?;
        }
        if let Some(h) = self.quiet_hours_start
            && h >= 24
        {
            return Err(format!("Invalid quiet_hours_start: {h}"));
        }
        if let Some(h) = self.quiet_hours_end
            && h >= 24
        {
            return Err(format!("Invalid quiet_hours_end: {h}"));
        }
        Ok(())
    }

    pub fn normalized(&self, now_secs: u64) -> Result<Self, String> {
        self.validate(now_secs)?;
        let kinds = normalize_kinds(&self.kinds)?;
        let mut muted = Vec::with_capacity(self.muted_pubkeys.len());
        for pk in &self.muted_pubkeys {
            let hex_pk = PublicKey::parse(pk.trim())
                .map_err(|e| format!("Invalid muted pubkey '{pk}': {e}"))?
                .to_hex();
            if !muted.contains(&hex_pk) {
                muted.push(hex_pk);
            }
        }
        Ok(Self {
            enabled: self.enabled,
            kinds,
            muted_pubkeys: muted,
            quiet_hours_start: self.quiet_hours_start,
            quiet_hours_end: self.quiet_hours_end,
            expires_at: self.expires_at,
        })
    }
}

/// Validate and serialize a NIP-XX registration payload for NIP-44 encryption.
pub fn serialize_nip_xx_register_payload(
    payload: &NipXxRegisterPayload,
    now_secs: u64,
) -> Result<String, String> {
    let clean = payload.normalized(now_secs)?;
    serde_json::to_string(&clean).map_err(|e| format!("Failed serializing NIP-XX register payload: {e}"))
}

/// Validate and serialize a NIP-XX deregistration payload for NIP-44 encryption.
pub fn serialize_nip_xx_deregister_payload(
    payload: &NipXxDeregisterPayload,
    now_secs: u64,
) -> Result<String, String> {
    let clean = payload.normalized(now_secs)?;
    serde_json::to_string(&clean)
        .map_err(|e| format!("Failed serializing NIP-XX deregister payload: {e}"))
}

/// Validate and serialize a NIP-XX preference payload for NIP-44 encryption.
pub fn serialize_nip_xx_prefs_payload(
    payload: &NipXxPrefsPayload,
    now_secs: u64,
) -> Result<String, String> {
    let clean = payload.normalized(now_secs)?;
    serde_json::to_string(&clean)
        .map_err(|e| format!("Failed serializing NIP-XX prefs payload: {e}"))
}

/// Build an unsigned NIP-XX control [`EventBuilder`] (`3079`/`3080`/`3083`)
/// from an already NIP-44-encrypted ciphertext targeting `server_pubkey`.
pub fn build_nip_xx_control_event_builder(
    kind: u16,
    server_pubkey: PublicKey,
    nip44_ciphertext: String,
    now_secs: u64,
    expires_at: u64,
) -> Result<EventBuilder, String> {
    if !matches!(kind, KIND_PUSH_REGISTER | KIND_PUSH_DEREGISTER | KIND_PUSH_PREFS) {
        return Err(format!("Unsupported NIP-XX control event kind: {kind}"));
    }
    if nip44_ciphertext.trim().is_empty() {
        return Err("NIP-XX ciphertext cannot be empty".to_string());
    }
    validate_nip_xx_validity_window(now_secs, expires_at)?;

    Ok(EventBuilder::new(Kind::Custom(kind), nip44_ciphertext)
        .tag(Tag::public_key(server_pubkey))
        .tag(Tag::expiration(Timestamp::from(expires_at)))
        .custom_created_at(Timestamp::from(now_secs)))
}

/// Encrypt and sign a NIP-XX registration event (`kind 3079`) with local `keys`.
pub fn build_nip_xx_register_event(
    keys: &Keys,
    server_pubkey: PublicKey,
    payload: &NipXxRegisterPayload,
    now_secs: u64,
) -> Result<Event, String> {
    let plaintext = serialize_nip_xx_register_payload(payload, now_secs)?;
    let ciphertext = nip44::encrypt(
        keys.secret_key(),
        &server_pubkey,
        &plaintext,
        Nip44Version::V2,
    )
    .map_err(|e| format!("NIP-44 encryption failed: {e}"))?;
    build_nip_xx_control_event_builder(
        KIND_PUSH_REGISTER,
        server_pubkey,
        ciphertext,
        now_secs,
        payload.expires_at,
    )?
    .finalize(keys)
    .map_err(|e| format!("Failed signing NIP-XX register event: {e}"))
}

/// Encrypt and sign a NIP-XX deregistration event (`kind 3080`) with local `keys`.
pub fn build_nip_xx_deregister_event(
    keys: &Keys,
    server_pubkey: PublicKey,
    payload: &NipXxDeregisterPayload,
    now_secs: u64,
) -> Result<Event, String> {
    let plaintext = serialize_nip_xx_deregister_payload(payload, now_secs)?;
    let ciphertext = nip44::encrypt(
        keys.secret_key(),
        &server_pubkey,
        &plaintext,
        Nip44Version::V2,
    )
    .map_err(|e| format!("NIP-44 encryption failed: {e}"))?;
    build_nip_xx_control_event_builder(
        KIND_PUSH_DEREGISTER,
        server_pubkey,
        ciphertext,
        now_secs,
        payload.expires_at,
    )?
    .finalize(keys)
    .map_err(|e| format!("Failed signing NIP-XX deregister event: {e}"))
}

/// Encrypt and sign a NIP-XX preference update event (`kind 3083`) with local `keys`.
pub fn build_nip_xx_prefs_event(
    keys: &Keys,
    server_pubkey: PublicKey,
    payload: &NipXxPrefsPayload,
    now_secs: u64,
) -> Result<Event, String> {
    let plaintext = serialize_nip_xx_prefs_payload(payload, now_secs)?;
    let ciphertext = nip44::encrypt(
        keys.secret_key(),
        &server_pubkey,
        &plaintext,
        Nip44Version::V2,
    )
    .map_err(|e| format!("NIP-44 encryption failed: {e}"))?;
    build_nip_xx_control_event_builder(
        KIND_PUSH_PREFS,
        server_pubkey,
        ciphertext,
        now_secs,
        payload.expires_at,
    )?
    .finalize(keys)
    .map_err(|e| format!("Failed signing NIP-XX prefs event: {e}"))
}

/// Validate the outer envelope of a NIP-XX control event (`3079`/`3080`/`3083`):
/// - valid BIP-340 signature and event ID
/// - recognized NIP-XX control kind
/// - `p` tag matching `expected_server_pubkey`
/// - `expiration` tag strictly in the future and `< 7 days` from both `now_secs`
///   and `event.created_at`
/// - non-empty ciphertext
///
/// Returns the verified expiration timestamp.
pub fn validate_nip_xx_control_event(
    event: &Event,
    expected_server_pubkey: PublicKey,
    now_secs: u64,
) -> Result<u64, String> {
    event
        .verify()
        .map_err(|e| format!("NIP-XX event signature verification failed: {e}"))?;
    let kind = event.kind.as_u16();
    if !matches!(kind, KIND_PUSH_REGISTER | KIND_PUSH_DEREGISTER | KIND_PUSH_PREFS) {
        return Err(format!("Unexpected NIP-XX control event kind: {kind}"));
    }
    let expected_hex = expected_server_pubkey.to_hex();
    let has_server_p = event.tags.iter().any(|tag| {
        let slice = tag.as_slice();
        slice.first().map(String::as_str) == Some("p")
            && slice
                .get(1)
                .is_some_and(|pk| pk.eq_ignore_ascii_case(&expected_hex))
    });
    if !has_server_p {
        return Err("NIP-XX control event missing expected push server 'p' tag".to_string());
    }
    let expires_at = event
        .tags
        .iter()
        .find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("expiration") {
                slice.get(1).and_then(|v| v.parse::<u64>().ok())
            } else {
                None
            }
        })
        .ok_or_else(|| "NIP-XX control event missing valid 'expiration' tag".to_string())?;
    validate_nip_xx_validity_window(now_secs, expires_at)?;
    validate_nip_xx_validity_window(event.created_at.as_secs(), expires_at)?;
    if event.content.trim().is_empty() {
        return Err("NIP-XX control event content is empty".to_string());
    }
    Ok(expires_at)
}

/// Decrypt and validate a NIP-XX registration event (`kind 3079`) on the server side.
pub fn decrypt_and_validate_nip_xx_register(
    server_keys: &Keys,
    event: &Event,
    now_secs: u64,
) -> Result<NipXxRegisterPayload, String> {
    if event.kind.as_u16() != KIND_PUSH_REGISTER {
        return Err(format!(
            "Expected kind {KIND_PUSH_REGISTER}, got {}",
            event.kind.as_u16()
        ));
    }
    let outer_exp = validate_nip_xx_control_event(event, server_keys.public_key(), now_secs)?;
    let plaintext = nip44::decrypt(server_keys.secret_key(), &event.pubkey, &event.content)
        .map_err(|e| format!("NIP-44 decryption failed: {e}"))?;
    let payload: NipXxRegisterPayload = serde_json::from_str(&plaintext)
        .map_err(|e| format!("Invalid NIP-XX register JSON: {e}"))?;
    if payload.expires_at != outer_exp {
        return Err("NIP-XX register inner expires_at does not match outer expiration tag".to_string());
    }
    payload.normalized(now_secs)
}

/// Decrypt and validate a NIP-XX deregistration event (`kind 3080`) on the server side.
pub fn decrypt_and_validate_nip_xx_deregister(
    server_keys: &Keys,
    event: &Event,
    now_secs: u64,
) -> Result<NipXxDeregisterPayload, String> {
    if event.kind.as_u16() != KIND_PUSH_DEREGISTER {
        return Err(format!(
            "Expected kind {KIND_PUSH_DEREGISTER}, got {}",
            event.kind.as_u16()
        ));
    }
    let outer_exp = validate_nip_xx_control_event(event, server_keys.public_key(), now_secs)?;
    let plaintext = nip44::decrypt(server_keys.secret_key(), &event.pubkey, &event.content)
        .map_err(|e| format!("NIP-44 decryption failed: {e}"))?;
    let payload: NipXxDeregisterPayload = serde_json::from_str(&plaintext)
        .map_err(|e| format!("Invalid NIP-XX deregister JSON: {e}"))?;
    if payload.expires_at != outer_exp {
        return Err(
            "NIP-XX deregister inner expires_at does not match outer expiration tag".to_string(),
        );
    }
    payload.normalized(now_secs)
}

/// Decrypt and validate a NIP-XX preference event (`kind 3083`) on the server side.
pub fn decrypt_and_validate_nip_xx_prefs(
    server_keys: &Keys,
    event: &Event,
    now_secs: u64,
) -> Result<NipXxPrefsPayload, String> {
    if event.kind.as_u16() != KIND_PUSH_PREFS {
        return Err(format!(
            "Expected kind {KIND_PUSH_PREFS}, got {}",
            event.kind.as_u16()
        ));
    }
    let outer_exp = validate_nip_xx_control_event(event, server_keys.public_key(), now_secs)?;
    let plaintext = nip44::decrypt(server_keys.secret_key(), &event.pubkey, &event.content)
        .map_err(|e| format!("NIP-44 decryption failed: {e}"))?;
    let payload: NipXxPrefsPayload = serde_json::from_str(&plaintext)
        .map_err(|e| format!("Invalid NIP-XX prefs JSON: {e}"))?;
    if payload.expires_at != outer_exp {
        return Err("NIP-XX prefs inner expires_at does not match outer expiration tag".to_string());
    }
    payload.normalized(now_secs)
}

// ---------------------------------------------------------------------------
// Protocol 2: HTTP Push Relay (kind 22242 -> p-tag-stripped kind 1059)
// ---------------------------------------------------------------------------

/// Validate a UnifiedPush endpoint URL (`https://`, public host, no embedded
/// credentials) and strip `?up=1` / `&up=1` query parameters cleanly while
/// preserving all other query parameters in order.
pub fn normalize_unifiedpush_endpoint(raw: &str) -> Result<String, String> {
    let mut parsed = validate_public_outbound_url(raw, false)?;
    parsed.set_fragment(None);
    let remaining: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, v)| !(k == "up" && v == "1"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    parsed.set_query(None);
    if !remaining.is_empty() {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in &remaining {
            pairs.append_pair(k, v);
        }
    }
    Ok(parsed.to_string())
}

/// Structured content carried inside an HTTP Push Relay `kind 22242`
/// authentication/registration event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpPushRegisterPayload {
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    #[serde(default)]
    pub kinds: Vec<u16>,
}

/// Build an unsigned `kind 22242` HTTP Push Relay registration [`EventBuilder`]
/// for signing via any active Nostr signer (`BlueSigner`).
pub fn build_http_push_register_event_builder(
    relay_url: &str,
    endpoint: &str,
    device_token: &str,
    kinds: &[u16],
    now_secs: u64,
) -> Result<EventBuilder, String> {
    let validated_relay = validate_http_push_relay_url(relay_url)?;
    let normalized_endpoint = normalize_unifiedpush_endpoint(endpoint)?;
    let token_trimmed = device_token.trim();
    validate_optional_token(Some(token_trimmed))?;
    let clean_kinds = normalize_kinds(kinds)?;

    let body = HttpPushRegisterPayload {
        endpoint: normalized_endpoint.clone(),
        token: token_trimmed.to_string(),
        kinds: clean_kinds.clone(),
    };
    let content = serde_json::to_string(&body)
        .map_err(|e| format!("Failed serializing HTTP push register payload: {e}"))?;

    let challenge = if token_trimmed.is_empty() {
        normalized_endpoint.as_str()
    } else {
        token_trimmed
    };

    let mut builder = EventBuilder::new(Kind::Authentication, content)
        .tag(Tag::custom("relay", [validated_relay]))
        .tag(Tag::custom("challenge", [challenge]))
        .tag(Tag::custom("endpoint", [normalized_endpoint]))
        .custom_created_at(Timestamp::from(now_secs));

    for kind in clean_kinds {
        builder = builder.tag(Tag::custom("k", [kind.to_string()]));
    }
    Ok(builder)
}

/// Build and sign a `kind 22242` HTTP Push Relay authentication/registration
/// event using local `keys`.
pub fn build_http_push_register_event(
    keys: &Keys,
    relay_url: &str,
    endpoint: &str,
    device_token: &str,
    kinds: &[u16],
    now_secs: u64,
) -> Result<Event, String> {
    build_http_push_register_event_builder(relay_url, endpoint, device_token, kinds, now_secs)?
        .finalize(keys)
        .map_err(|e| format!("Failed signing HTTP push register event: {e}"))
}

/// Parse and cryptographically verify an incoming HTTP push wake payload
/// containing an outer NIP-59 `kind 1059` gift wrap whose recipient `p` tags
/// may have been stripped by the push distributor for recipient privacy.
pub fn parse_stripped_push_gift_wrap(json: &str) -> Result<Event, String> {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return Err("Push gift wrap JSON is empty".to_string());
    }
    if trimmed.len() > MAX_PUSH_GIFT_WRAP_BYTES {
        return Err(format!(
            "Push gift wrap exceeds maximum size ({MAX_PUSH_GIFT_WRAP_BYTES} bytes)"
        ));
    }
    let event =
        Event::from_json(trimmed).map_err(|e| format!("Invalid push gift wrap JSON: {e}"))?;
    if event.kind != Kind::GiftWrap {
        return Err(format!(
            "Expected kind 1059 gift wrap, got kind {}",
            event.kind.as_u16()
        ));
    }
    if event.content.trim().is_empty() {
        return Err("Push gift wrap ciphertext content is empty".to_string());
    }
    // Verify outer Schnorr signature and event ID without requiring any `p` tag.
    event
        .verify()
        .map_err(|e| format!("Push gift wrap signature verification failed: {e}"))?;
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_NOW: u64 = 1_770_000_000;

    #[test]
    fn normalize_unifiedpush_endpoint_strips_up_param_and_preserves_others() {
        assert_eq!(
            normalize_unifiedpush_endpoint("https://ntfy.example.org/up1234?up=1").unwrap(),
            "https://ntfy.example.org/up1234"
        );
        assert_eq!(
            normalize_unifiedpush_endpoint("https://push.example.org/hook?foo=bar&up=1&baz=42")
                .unwrap(),
            "https://push.example.org/hook?foo=bar&baz=42"
        );
        assert_eq!(
            normalize_unifiedpush_endpoint("https://push.example.org/hook?up=1&token=xyz")
                .unwrap(),
            "https://push.example.org/hook?token=xyz"
        );
        assert_eq!(
            normalize_unifiedpush_endpoint("https://push.example.org/hook?a=1&up=1").unwrap(),
            "https://push.example.org/hook?a=1"
        );
        // Non-`1` values for `up` are preserved intact.
        assert_eq!(
            normalize_unifiedpush_endpoint("https://push.example.org/hook?up=2&k=v").unwrap(),
            "https://push.example.org/hook?up=2&k=v"
        );
    }

    #[test]
    fn normalize_unifiedpush_endpoint_rejects_http_credentials_and_private_hosts() {
        for bad in [
            "http://ntfy.example.org/up1234?up=1",
            "https://user:pass@ntfy.example.org/up1234",
            "https://127.0.0.1/up1234?up=1",
            "https://localhost/up1234?up=1",
            "https://10.0.0.5/up1234",
            "https://192.168.1.20/up1234",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/up1234",
            "wss://push.example.org/up1234",
        ] {
            assert!(
                normalize_unifiedpush_endpoint(bad).is_err(),
                "expected endpoint rejection for {bad}"
            );
        }
    }

    #[test]
    fn nip_xx_register_deregister_and_prefs_round_trip() {
        let user_keys = Keys::generate();
        let server_keys = Keys::generate();
        let muted = Keys::generate().public_key().to_hex();
        let expires_at = BASE_NOW + 6 * 86_400; // < 7d

        // 1. Register (kind 3079)
        let reg = NipXxRegisterPayload {
            endpoint: "https://push.example.org/unified/abc?up=1&ch=main".to_string(),
            token: Some("tok_12345".to_string()),
            platform: "UnifiedPush".to_string(),
            relays: vec![
                "wss://relay.example.org".to_string(),
                "wss://relay.example.org/".to_string(),
            ],
            kinds: vec![1, 1059, 9735, 1059],
            expires_at,
        };
        let reg_event =
            build_nip_xx_register_event(&user_keys, server_keys.public_key(), &reg, BASE_NOW)
                .expect("register event");
        assert_eq!(reg_event.kind.as_u16(), KIND_PUSH_REGISTER);
        let decoded_reg =
            decrypt_and_validate_nip_xx_register(&server_keys, &reg_event, BASE_NOW + 10)
                .expect("decrypt register");
        assert_eq!(
            decoded_reg.endpoint,
            "https://push.example.org/unified/abc?ch=main"
        );
        assert_eq!(decoded_reg.platform, "unifiedpush");
        assert_eq!(decoded_reg.kinds, vec![1, 1059, 9735]);
        assert_eq!(decoded_reg.relays, vec!["wss://relay.example.org/"]);

        // 2. Deregister (kind 3080)
        let dereg = NipXxDeregisterPayload {
            endpoint: Some("https://push.example.org/unified/abc?up=1".to_string()),
            token: None,
            platform: Some("unifiedpush".to_string()),
            expires_at,
        };
        let dereg_event =
            build_nip_xx_deregister_event(&user_keys, server_keys.public_key(), &dereg, BASE_NOW)
                .expect("deregister event");
        assert_eq!(dereg_event.kind.as_u16(), KIND_PUSH_DEREGISTER);
        let decoded_dereg =
            decrypt_and_validate_nip_xx_deregister(&server_keys, &dereg_event, BASE_NOW + 10)
                .expect("decrypt deregister");
        assert_eq!(
            decoded_dereg.endpoint.as_deref(),
            Some("https://push.example.org/unified/abc")
        );

        // 3. Preferences (kind 3083)
        let prefs = NipXxPrefsPayload {
            enabled: true,
            kinds: vec![1, 1059, 445],
            muted_pubkeys: vec![muted.clone()],
            quiet_hours_start: Some(22),
            quiet_hours_end: Some(7),
            expires_at,
        };
        let prefs_event =
            build_nip_xx_prefs_event(&user_keys, server_keys.public_key(), &prefs, BASE_NOW)
                .expect("prefs event");
        assert_eq!(prefs_event.kind.as_u16(), KIND_PUSH_PREFS);
        let decoded_prefs =
            decrypt_and_validate_nip_xx_prefs(&server_keys, &prefs_event, BASE_NOW + 10)
                .expect("decrypt prefs");
        assert!(decoded_prefs.enabled);
        assert_eq!(decoded_prefs.muted_pubkeys, vec![muted]);
        assert_eq!(decoded_prefs.quiet_hours_start, Some(22));
        assert_eq!(decoded_prefs.quiet_hours_end, Some(7));
    }

    #[test]
    fn nip_xx_enforces_strict_under_seven_day_window_and_url_hygiene() {
        let user_keys = Keys::generate();
        let server_keys = Keys::generate();

        // Exactly 7 days MUST be rejected (`< 7d`).
        assert!(validate_nip_xx_validity_window(BASE_NOW, BASE_NOW + NIP_XX_MAX_WINDOW_SECS).is_err());
        assert!(validate_nip_xx_validity_window(BASE_NOW, BASE_NOW).is_err());
        assert!(
            validate_nip_xx_validity_window(BASE_NOW, BASE_NOW + NIP_XX_MAX_WINDOW_SECS - 1)
                .is_ok()
        );

        let too_long = NipXxRegisterPayload {
            endpoint: "https://push.example.org/ep".to_string(),
            token: None,
            platform: "unifiedpush".to_string(),
            relays: vec!["wss://relay.example.org".to_string()],
            kinds: vec![1059],
            expires_at: BASE_NOW + NIP_XX_MAX_WINDOW_SECS,
        };
        assert!(
            build_nip_xx_register_event(&user_keys, server_keys.public_key(), &too_long, BASE_NOW)
                .is_err()
        );

        // Plaintext ws:// relay URL must be rejected.
        let bad_relay = NipXxRegisterPayload {
            endpoint: "https://push.example.org/ep".to_string(),
            token: None,
            platform: "unifiedpush".to_string(),
            relays: vec!["ws://relay.example.org".to_string()],
            kinds: vec![1059],
            expires_at: BASE_NOW + 3_600,
        };
        assert!(
            build_nip_xx_register_event(&user_keys, server_keys.public_key(), &bad_relay, BASE_NOW)
                .is_err()
        );

        // Expired event must fail server validation.
        let valid = NipXxRegisterPayload {
            endpoint: "https://push.example.org/ep".to_string(),
            token: None,
            platform: "unifiedpush".to_string(),
            relays: vec!["wss://relay.example.org".to_string()],
            kinds: vec![1059],
            expires_at: BASE_NOW + 60,
        };
        let ev =
            build_nip_xx_register_event(&user_keys, server_keys.public_key(), &valid, BASE_NOW)
                .unwrap();
        assert!(decrypt_and_validate_nip_xx_register(&server_keys, &ev, BASE_NOW + 61).is_err());
    }

    #[test]
    fn http_push_register_event_builds_signed_kind_22242_with_clean_endpoint() {
        let user_keys = Keys::generate();
        let ev = build_http_push_register_event(
            &user_keys,
            "https://push-relay.example.org/register",
            "https://ntfy.example.org/topic1?up=1&auth=abc",
            "device-token-99",
            &[1059, 1, 1059, 9735],
            BASE_NOW,
        )
        .expect("signed kind 22242 event");

        assert_eq!(ev.kind, Kind::Authentication);
        assert!(ev.verify().is_ok());

        let parsed: HttpPushRegisterPayload =
            serde_json::from_str(&ev.content).expect("valid register JSON");
        assert_eq!(parsed.endpoint, "https://ntfy.example.org/topic1?auth=abc");
        assert_eq!(parsed.token, "device-token-99");
        assert_eq!(parsed.kinds, vec![1059, 1, 9735]);

        let endpoint_tag = ev
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some("endpoint"))
            .and_then(|t| t.as_slice().get(1))
            .map(String::as_str);
        assert_eq!(endpoint_tag, Some("https://ntfy.example.org/topic1?auth=abc"));
    }

    #[test]
    fn parse_stripped_push_gift_wrap_accepts_missing_p_tags_and_rejects_tampering() {
        let ephemeral = Keys::generate();
        let receiver = Keys::generate();
        let ciphertext = nip44::encrypt(
            ephemeral.secret_key(),
            &receiver.public_key(),
            "{\"kind\":13}",
            Nip44Version::V2,
        )
        .expect("nip44");

        // Build a privacy-preserving kind 1059 with ZERO `p` tags.
        let stripped = EventBuilder::new(Kind::GiftWrap, ciphertext)
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .expect("sign stripped 1059");
        assert!(stripped.tags.is_empty());

        let parsed = parse_stripped_push_gift_wrap(&stripped.as_json())
            .expect("stripped kind 1059 must verify");
        assert_eq!(parsed.id, stripped.id);
        assert!(parsed.tags.is_empty());

        // Wrong kind rejected.
        let wrong_kind = EventBuilder::new(Kind::TextNote, "hello")
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .unwrap();
        assert!(parse_stripped_push_gift_wrap(&wrong_kind.as_json()).is_err());

        // Tampered content breaks BIP-340 signature verification.
        let mut tampered_val: serde_json::Value =
            serde_json::from_str(&stripped.as_json()).unwrap();
        tampered_val["content"] = serde_json::Value::String("tampered".to_string());
        let tampered_json = serde_json::to_string(&tampered_val).unwrap();
        assert!(parse_stripped_push_gift_wrap(&tampered_json).is_err());
    }
}
