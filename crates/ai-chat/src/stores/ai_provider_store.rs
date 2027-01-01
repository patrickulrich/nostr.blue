use dioxus::core::spawn_forever;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::result::Result;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::platform::storage;
use crate::services::ppq::{PpqChatOptions, PPQ_CHAT_BASE_URL};
use crate::services::routstr::{routstr_v1_base_url, ROUTSTR_BASE_URL};
use crate::stores::nostr_client;
use crate::stores::relay::{wait_for_user_relays, USER_RELAYS_APPLIED};
use nostrblue_core::prefs_types::Nip78LoadState;

/// The key the AI provider state is cached under. Shared with the unified
/// preference blob, which snapshots the credentials from this cache.
pub const STORAGE_KEY: &str = "nostr_blue_ai_provider_state";
const SHAKESPEARE_PROVIDER_ID: &str = "shakespeare";
pub const PPQ_PROVIDER_ID: &str = "ppq";
pub const ROUTSTR_PROVIDER_ID: &str = "routstr";
const APP_DATA_KIND: u16 = 30078;
const CREDENTIALS_D_TAG: &str = "nostr.blue/ai_credentials";
static PROVIDER_STATE_SAVE_EVENT_ID: AtomicU64 = AtomicU64::new(0);
pub static PROVIDER_STATE_SAVE_EVENT: GlobalSignal<Option<ProviderStateSaveEvent>> =
    Signal::global(|| None);
/// NIP-78 load-state machine for retry gating (mirrors sidebar/reactions pattern).
pub static AI_PROVIDER_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);

/// Renders as `[REDACTED]` in `Debug` output. Used for every secret field
/// in the manual `Debug` impls below.
struct Redacted;

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum AiProviderKind {
    Ppq,
    OpenAiCompatible,
    Anthropic,
}

/// Manual `Debug`: `api_key` is a bearer credential and must never reach
/// logs, panic payloads (`__rust_panic__` is persisted to localStorage) or
/// `Debug`-printed errors. Non-secret fields stay visible for debugging.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomAiProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub provider_kind: AiProviderKind,
    #[serde(default)]
    pub default_model: Option<String>,
}

impl std::fmt::Debug for CustomAiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomAiProvider")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("api_key", &Redacted)
            .field("provider_kind", &self.provider_kind)
            .field("default_model", &self.default_model)
            .finish()
    }
}

/// Manual `Debug`: `api_key` and `managed_api_key` are bearer credentials
/// and print as `[REDACTED]`. `credit_id` / `active_api_key_id` are
/// identifiers, not credentials, and stay visible.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PpqAccountState {
    pub credit_id: String,
    pub api_key: String,
    #[serde(default)]
    pub managed_api_key: Option<String>,
    #[serde(default)]
    pub active_api_key_id: Option<String>,
}

impl std::fmt::Debug for PpqAccountState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PpqAccountState")
            .field("credit_id", &self.credit_id)
            .field("api_key", &Redacted)
            .field("managed_api_key", &Redacted)
            .field("active_api_key_id", &self.active_api_key_id)
            .finish()
    }
}

fn default_true() -> bool {
    true
}

/// User-configured Streamable HTTP MCP server for AI Chat tool discovery.
///
/// Manual `Debug`: `bearer_token` prints as `[REDACTED]` so secrets never reach
/// logs or persisted panic payloads.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomMcpServer {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl std::fmt::Debug for CustomMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomMcpServer")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("endpoint", &self.endpoint)
            .field("bearer_token", &Redacted)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Manual `Debug`: every nested secret (`custom_providers[].api_key`,
/// `ppq_account` keys, `routstr_api_key`, `custom_mcp_servers[].bearer_token`)
/// prints as `[REDACTED]` through the redacted impls on the nested types.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiProviderState {
    pub selected_provider_id: String,
    #[serde(default)]
    pub selected_model_by_provider: HashMap<String, String>,
    #[serde(default)]
    pub custom_providers: Vec<CustomAiProvider>,
    #[serde(default)]
    pub ppq_account: Option<PpqAccountState>,
    #[serde(default)]
    pub routstr_api_key: Option<String>,
    /// Optional custom Routstr node URL (defaults to `https://api.routstr.com`).
    #[serde(default)]
    pub routstr_base_url: Option<String>,
    /// Per-request PPQ privacy, search, and auto-routing flags.
    #[serde(default)]
    pub ppq_options: PpqChatOptions,
    /// User-pinned favorite model IDs per provider.
    #[serde(default)]
    pub pinned_models_by_provider: HashMap<String, Vec<String>>,
    /// Enable Brainstorm Web-of-Trust & Search MCP tools (`search.brainstorm.world/mcp/<npub>`
    /// + ORE trust tools via `api.brainstorm.world`).
    #[serde(default = "default_true")]
    pub enable_brainstorm_mcp: bool,
    /// Optional user-configured Streamable HTTP MCP servers.
    #[serde(default)]
    pub custom_mcp_servers: Vec<CustomMcpServer>,
}

impl std::fmt::Debug for AiProviderState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiProviderState")
            .field("selected_provider_id", &self.selected_provider_id)
            .field("selected_model_by_provider", &self.selected_model_by_provider)
            .field("custom_providers", &self.custom_providers)
            .field("ppq_account", &self.ppq_account)
            .field("routstr_api_key", &Redacted)
            .field("routstr_base_url", &self.routstr_base_url)
            .field("ppq_options", &self.ppq_options)
            .field("pinned_models_by_provider", &self.pinned_models_by_provider)
            .field("enable_brainstorm_mcp", &self.enable_brainstorm_mcp)
            .field("custom_mcp_servers", &self.custom_mcp_servers)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderStateSaveEvent {
    pub event_id: u64,
    pub session_gen: u64,
    pub snapshot: AiProviderState,
    pub result: Result<(), String>,
}

/// Default provider selection for a fresh installation.
///
/// When `direct_digital_payments` is enabled (Web, Desktop, FOSS Android), PPQ
/// is selected by default. When `direct_digital_payments` is disabled (Play
/// Store BYOK builds), default to empty so fresh installs land on the dedicated
/// BYOK provider setup gate instead of prompting for a PPQ Credit ID.
pub fn default_selected_provider_id() -> String {
    #[cfg(feature = "direct_digital_payments")]
    {
        PPQ_PROVIDER_ID.to_string()
    }
    #[cfg(not(feature = "direct_digital_payments"))]
    {
        String::new()
    }
}

impl Default for AiProviderState {
    fn default() -> Self {
        Self {
            selected_provider_id: default_selected_provider_id(),
            selected_model_by_provider: HashMap::new(),
            custom_providers: Vec::new(),
            ppq_account: None,
            routstr_api_key: None,
            routstr_base_url: None,
            ppq_options: PpqChatOptions::default(),
            pinned_models_by_provider: HashMap::new(),
            enable_brainstorm_mcp: true,
            custom_mcp_servers: Vec::new(),
        }
    }
}

/// Manual `Debug`: every variant carries a bearer credential (or a Cashu
/// token for Routstr) — all print as `[REDACTED]`; only the variant name is
/// visible.
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderAuth {
    PpqManaged { api_key: Option<String> },
    Routstr { api_key: Option<String> },
    BearerToken(String),
    XApiKey(String),
}

impl std::fmt::Debug for ProviderAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderAuth::PpqManaged { .. } => f
                .debug_struct("PpqManaged")
                .field("api_key", &Redacted)
                .finish(),
            ProviderAuth::Routstr { .. } => f.debug_struct("Routstr").field("api_key", &Redacted).finish(),
            ProviderAuth::BearerToken(_) => f.debug_tuple("BearerToken").field(&Redacted).finish(),
            ProviderAuth::XApiKey(_) => f.debug_tuple("XApiKey").field(&Redacted).finish(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub provider_kind: AiProviderKind,
    pub auth: ProviderAuth,
    pub is_builtin: bool,
    pub default_model: Option<String>,
}

impl AiProviderConfig {
    pub fn requires_setup(&self) -> bool {
        match &self.auth {
            ProviderAuth::PpqManaged { api_key } | ProviderAuth::Routstr { api_key } => {
                api_key.as_deref().unwrap_or("").trim().is_empty()
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub fn supports_tools(&self) -> bool {
        true
    }

    pub fn authentication_label(&self) -> &'static str {
        match &self.auth {
            ProviderAuth::PpqManaged { .. } => "Managed API Key",
            ProviderAuth::Routstr { .. } => {
                #[cfg(feature = "direct_digital_payments")]
                {
                    "API Key or Cashu Token"
                }
                #[cfg(not(feature = "direct_digital_payments"))]
                {
                    "API Key"
                }
            }
            ProviderAuth::BearerToken(k) | ProviderAuth::XApiKey(k) => {
                if k.trim().is_empty() {
                    "None (Local)"
                } else {
                    "API Key"
                }
            }
        }
    }
}

pub fn ppq_provider(account: Option<&PpqAccountState>) -> AiProviderConfig {
    AiProviderConfig {
        id: PPQ_PROVIDER_ID.to_string(),
        name: "PPQ".to_string(),
        base_url: PPQ_CHAT_BASE_URL.to_string(),
        provider_kind: AiProviderKind::Ppq,
        auth: ProviderAuth::PpqManaged {
            api_key: account.and_then(|account| {
                let selected_key = account
                    .managed_api_key
                    .as_deref()
                    .filter(|key| !key.trim().is_empty())
                    .unwrap_or(account.api_key.as_str());
                let trimmed = selected_key.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }),
        },
        is_builtin: true,
        default_model: None,
    }
}

pub fn routstr_provider(api_key: Option<&str>) -> AiProviderConfig {
    routstr_provider_with_base(api_key, None)
}

pub fn routstr_provider_with_base(
    api_key: Option<&str>,
    base_url: Option<&str>,
) -> AiProviderConfig {
    let resolved_base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| routstr_v1_base_url(Some(s)))
        .unwrap_or_else(|| ROUTSTR_BASE_URL.to_string());
    AiProviderConfig {
        id: ROUTSTR_PROVIDER_ID.to_string(),
        name: "Routstr".to_string(),
        base_url: resolved_base,
        provider_kind: AiProviderKind::OpenAiCompatible,
        auth: ProviderAuth::Routstr {
            api_key: api_key
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
        },
        is_builtin: true,
        default_model: None,
    }
}

/// Resolve the user's configured model for `provider` by checking
/// `state.selected_model_by_provider` first, then `provider.default_model`.
///
/// Returns `None` when neither is configured so callers can dynamically
/// discover a supported model from the provider's `/v1/models` endpoint before
/// falling back to [`fallback_model_for_provider`].
pub fn preferred_model_for_provider(
    state: &AiProviderState,
    provider: &AiProviderConfig,
) -> Option<String> {
    state
        .selected_model_by_provider
        .get(&provider.id)
        .map(|m| m.trim())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .or_else(|| {
            provider
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string)
        })
}

/// Last-resort fallback model ID when no user-selected model, provider default,
/// or live `/v1/models` catalog is available.
pub fn fallback_model_for_provider(provider: &AiProviderConfig) -> &'static str {
    if provider.provider_kind == AiProviderKind::Anthropic {
        "claude-sonnet-4-20250514"
    } else if provider.id == ROUTSTR_PROVIDER_ID {
        "openai/gpt-4o-mini"
    } else {
        "gpt-4o-mini"
    }
}

/// 1-click custom provider presets offered in AI Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CustomProviderPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: &'static str,
    pub is_anthropic: bool,
    pub default_model_hint: &'static str,
    pub api_key_placeholder: &'static str,
}

pub const CUSTOM_PROVIDER_PRESETS: &[CustomProviderPreset] = &[
    CustomProviderPreset {
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        is_anthropic: false,
        default_model_hint: "gpt-4o",
        api_key_placeholder: "sk-...",
    },
    CustomProviderPreset {
        id: "anthropic",
        name: "Anthropic",
        base_url: "https://api.anthropic.com/v1",
        is_anthropic: true,
        default_model_hint: "claude-sonnet-4-20250514",
        api_key_placeholder: "sk-ant-...",
    },
    CustomProviderPreset {
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        is_anthropic: false,
        default_model_hint: "anthropic/claude-sonnet-4",
        api_key_placeholder: "sk-or-...",
    },
    CustomProviderPreset {
        id: "ollama",
        name: "Ollama (Local)",
        base_url: "http://127.0.0.1:11434/v1",
        is_anthropic: false,
        default_model_hint: "llama3.2",
        api_key_placeholder: "ollama",
    },
];

pub fn resolve_providers(state: &AiProviderState) -> Vec<AiProviderConfig> {
    let mut providers = vec![
        ppq_provider(state.ppq_account.as_ref()),
        routstr_provider_with_base(
            state.routstr_api_key.as_deref(),
            state.routstr_base_url.as_deref(),
        ),
    ];
    providers.extend(
        state
            .custom_providers
            .iter()
            .map(|provider| {
                let auth = match provider.provider_kind {
                    AiProviderKind::Anthropic => ProviderAuth::XApiKey(provider.api_key.clone()),
                    AiProviderKind::Ppq | AiProviderKind::OpenAiCompatible => {
                        ProviderAuth::BearerToken(provider.api_key.clone())
                    }
                };
                AiProviderConfig {
                    id: provider.id.clone(),
                    name: provider.name.clone(),
                    base_url: provider.base_url.clone(),
                    provider_kind: provider.provider_kind.clone(),
                    auth,
                    is_builtin: false,
                    default_model: provider.default_model.clone(),
                }
            }),
    );
    providers
}

/// Ensure `state.selected_provider_id` points to a valid provider when one is
/// selected, falling back to PPQ when `direct_digital_payments` is enabled or
/// to the first configured BYOK custom provider (or empty sentinel for the BYOK
/// setup gate) when `direct_digital_payments` is disabled.
pub fn normalize_selected_provider_id(
    state: &mut AiProviderState,
    resolved: &[AiProviderConfig],
) {
    if !state.selected_provider_id.is_empty()
        && resolved.iter().any(|p| p.id == state.selected_provider_id)
    {
        return;
    }
    #[cfg(feature = "direct_digital_payments")]
    {
        state.selected_provider_id = PPQ_PROVIDER_ID.to_string();
    }
    #[cfg(not(feature = "direct_digital_payments"))]
    {
        if let Some(custom) = resolved.iter().find(|p| !p.is_builtin) {
            state.selected_provider_id = custom.id.clone();
        } else if let Some(ready) = resolved.iter().find(|p| !p.requires_setup()) {
            state.selected_provider_id = ready.id.clone();
        } else {
            state.selected_provider_id.clear();
        }
    }
}

/// Resolve the currently active provider for UI/chat execution.
///
/// Under `direct_digital_payments`, falls back to PPQ if nothing matches.
/// Under `not(feature = "direct_digital_payments")` (Play Store BYOK), returns
/// `None` when no provider is selected and no BYOK provider is configured so
/// callers render the dedicated BYOK setup gate instead of `PpqSetupGate`.
pub fn resolve_active_provider(
    providers: &[AiProviderConfig],
    state: &AiProviderState,
) -> Option<AiProviderConfig> {
    if !state.selected_provider_id.is_empty()
        && let Some(found) = providers
            .iter()
            .find(|p| p.id == state.selected_provider_id)
    {
        return Some(found.clone());
    }
    #[cfg(feature = "direct_digital_payments")]
    {
        Some(ppq_provider(state.ppq_account.as_ref()))
    }
    #[cfg(not(feature = "direct_digital_payments"))]
    {
        providers
            .iter()
            .find(|p| !p.is_builtin)
            .or_else(|| providers.iter().find(|p| !p.requires_setup()))
            .cloned()
    }
}

pub fn sanitize_provider_input(input: &str) -> String {
    input.trim().to_string()
}

pub fn normalize_base_url(input: &str) -> String {
    input.trim().trim_end_matches('/').to_string()
}

fn migrate_legacy_state(mut state: AiProviderState) -> AiProviderState {
    if state.selected_provider_id == SHAKESPEARE_PROVIDER_ID {
        state.selected_provider_id = default_selected_provider_id();
    }
    state
}

/// Normalize an optional pubkey (hex or npub) into a lowercase hex account scope.
pub fn normalize_account_scope(pubkey: Option<&str>) -> Option<String> {
    let raw = pubkey?.trim();
    if raw.is_empty() {
        return None;
    }
    crate::utils::nips::nip19::normalize_pubkey(raw)
        .ok()
        .or_else(|| {
            let lower = raw.to_ascii_lowercase();
            (!lower.is_empty()).then_some(lower)
        })
}

/// Compute the account-scoped storage key for AI provider credentials.
///
/// Authenticated accounts store under `nostr_blue_ai_provider_state_{pubkey_hex}`;
/// logged-out sessions use `nostr_blue_ai_provider_state_anonymous` so accounts
/// never read or overwrite another account's API keys or MCP bearer tokens.
pub fn storage_key_for_pubkey(pubkey: Option<&str>) -> String {
    match normalize_account_scope(pubkey) {
        Some(pk) => format!("{STORAGE_KEY}_{pk}"),
        None => format!("{STORAGE_KEY}_anonymous"),
    }
}

/// Current active pubkey, safe both inside and outside the Dioxus runtime.
fn active_pubkey_raw() -> Option<String> {
    if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone()
    } else {
        crate::stores::auth_store::mirrored_pubkey()
    }
}

/// Active account's scoped storage key.
pub fn active_storage_key() -> String {
    storage_key_for_pubkey(active_pubkey_raw().as_deref())
}

struct PendingRelayState {
    session_gen: u64,
    storage_key: String,
    state: AiProviderState,
}

static PENDING_RELAY_STATE: OnceLock<Mutex<Option<PendingRelayState>>> = OnceLock::new();

fn pending_relay_state() -> &'static Mutex<Option<PendingRelayState>> {
    PENDING_RELAY_STATE.get_or_init(|| Mutex::new(None))
}

/// Whether a relay-delivered credential snapshot is waiting for the active
/// session and account key.
pub fn has_pending_relay_state() -> bool {
    let session_gen = crate::stores::auth_store::session_generation();
    let storage_key = active_storage_key();
    pending_relay_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|entry| entry.session_gen == session_gen && entry.storage_key == storage_key)
}

fn take_pending_relay_state(session_gen: u64, storage_key: &str) -> Option<AiProviderState> {
    let mut guard = pending_relay_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let matches = guard
        .as_ref()
        .is_some_and(|entry| entry.session_gen == session_gen && entry.storage_key == storage_key);
    if matches {
        guard.take().map(|entry| entry.state)
    } else {
        // Drop any stale cross-session/cross-account relay state immediately.
        if guard.is_some() {
            *guard = None;
        }
        None
    }
}

/// Remove any persisted pending PPQ top-up invoice for `pubkey` (or the
/// anonymous session) so logout/account-switch never leaves plaintext invoices
/// in local storage.
#[cfg(feature = "direct_digital_payments")]
pub fn clear_pending_ppq_invoice_for_pubkey(pubkey: Option<&str>) {
    let account_key = crate::stores::ai_chat_store::account_key_for_pubkey(pubkey);
    crate::components::ppq_settings_panel::clear_pending_ppq_invoice(&account_key);
}

pub fn clear_relay_state() {
    #[cfg(feature = "direct_digital_payments")]
    {
        clear_pending_ppq_invoice_for_pubkey(active_pubkey_raw().as_deref());
    }
    *pending_relay_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    if dioxus::core::Runtime::try_current().is_some() {
        *AI_PROVIDER_STATE.write() = Nip78LoadState::default();
        *PROVIDER_STATE_SAVE_EVENT.write() = None;
    }
}

/// Clear every local copy of the AI-provider credentials for `pubkey` (or the
/// currently active session when called via [`clear_local_credentials`]), plus
/// any legacy unscoped entries, so the next account never reads the previous
/// account's API keys.
///
/// Async only because the IndexedDB delete is. Best-effort: a failed
/// IndexedDB delete is logged, not propagated — logout must not be
/// blocked by it.
pub async fn clear_local_credentials_for_pubkey(pubkey: Option<&str>) {
    #[cfg(feature = "direct_digital_payments")]
    clear_pending_ppq_invoice_for_pubkey(pubkey);
    let scoped_key = storage_key_for_pubkey(pubkey);
    clear_local_credentials_for_key(&scoped_key).await;
}

async fn clear_local_credentials_for_key(scoped_key: &str) {
    if let Err(e) = crate::platform::secure_storage::delete_secret_async(scoped_key).await {
        log::warn!("clear_local_credentials: failed to delete scoped secure cache: {e}");
    }
    if let Err(e) = storage::delete(scoped_key) {
        log::warn!("clear_local_credentials: failed to delete scoped local cache: {e}");
    }
    // Also purge any legacy unscoped entries left behind by older versions.
    if scoped_key != STORAGE_KEY {
        if let Err(e) = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY).await {
            log::warn!("clear_local_credentials: failed to delete legacy secure cache: {e}");
        }
        if let Err(e) = storage::delete(STORAGE_KEY) {
            log::warn!("clear_local_credentials: failed to delete legacy local cache: {e}");
        }
    }
    #[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
    {
        if let Err(e) = web_db::clear_state().await {
            log::warn!("clear_local_credentials: failed to clear IndexedDB record: {e}");
        }
    }
    clear_relay_state();
}

pub async fn clear_local_credentials() {
    let scoped_key = active_storage_key();
    clear_local_credentials_for_key(&scoped_key).await;
}

/// The migration fallback for a main blob that carries no AI credentials:
/// read the standalone encrypted `nostr.blue/ai_credentials` event. A no-op
/// once credentials have been applied in this session, from the blob or
/// from here — which is how `user_prefs::migration` skips it.
pub async fn sync_provider_state_from_relays() {
    if !crate::stores::auth_store::is_authenticated() {
        return;
    }
    let session_gen = crate::stores::auth_store::session_generation();
    // Guard against duplicate concurrent loads. Allow retry on Failed.
    {
        let state = AI_PROVIDER_STATE.peek().clone();
        if state.is_loading() {
            return;
        }
        if matches!(state, Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults) {
            return;
        }
        *AI_PROVIDER_STATE.write() = Nip78LoadState::Loading;
    }
    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => {
            *AI_PROVIDER_STATE.write() = Nip78LoadState::Failed("Client not ready".into());
            return;
        }
    };
    let pubkey = match nostr_client::get_cached_pubkey() {
        Ok(pk) => pk,
        Err(_) => {
            *AI_PROVIDER_STATE.write() = Nip78LoadState::LoadedDefaults;
            return;
        }
    };
    let signer = match crate::stores::signer::get_signer() {
        Some(s) => s.as_nostr_signer(),
        None => {
            log::warn!("sync_provider_state: no signer");
            *AI_PROVIDER_STATE.write() = Nip78LoadState::Failed("No signer".into());
            return;
        }
    };
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "ai_provider_store::sync_provider_state_from_relays",
    )
    .await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(APP_DATA_KIND))
        .identifier(CREDENTIALS_D_TAG)
        .limit(1);
    let event = match crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        std::time::Duration::from_secs(6),
    )
    .await
    {
        Ok(Some(e)) => e,
        Ok(None) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            log::debug!("sync_provider_state: no encrypted event found on relays");
            // Distinguish "user relays not applied" (Failed → retry) from
            // "genuinely no credentials" (LoadedDefaults).
            *AI_PROVIDER_STATE.write() = if !*USER_RELAYS_APPLIED.peek() {
                Nip78LoadState::Failed("User relays not applied, retry needed".into())
            } else {
                Nip78LoadState::LoadedDefaults
            };
            return;
        }
        Err(e) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            log::warn!("sync_provider_state: fetch failed: {}", e);
            *AI_PROVIDER_STATE.write() = Nip78LoadState::Failed(e);
            return;
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    if event.content.is_empty() {
        *AI_PROVIDER_STATE.write() = Nip78LoadState::LoadedDefaults;
        return;
    }
    let decrypted = match signer.nip44_decrypt(&event.pubkey, &event.content).await {
        Ok(d) => d,
        Err(e) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            log::warn!("sync_provider_state: decrypt failed: {}", e);
            *AI_PROVIDER_STATE.write() = Nip78LoadState::Failed(format!("Decrypt: {e}"));
            return;
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    match serde_json::from_str::<AiProviderState>(&decrypted) {
        Ok(relay_state) => {
            let migrated = migrate_legacy_state(relay_state);
            log::info!(
                "sync_provider_state: loaded state from relays (provider={}, {} custom providers)",
                migrated.selected_provider_id,
                migrated.custom_providers.len()
            );
            apply_credentials(migrated);
        }
        Err(e) => {
            log::warn!("sync_provider_state: parse failed: {}", e);
            *AI_PROVIDER_STATE.write() = Nip78LoadState::Failed(format!("Parse: {e}"));
        }
    }
}

/// Whether a blob's AI state carries anything at all. A blob written before
/// the snapshot read the real state holds exactly `AiProviderState::default()`
/// ("no custom providers, no keys"): applying that would log a device with
/// working keys out of its AI providers.
pub fn has_credentials(state: &AiProviderState) -> bool {
    *state != AiProviderState::default()
}

/// Hand a state loaded from relays to the UI: cache it, park it for the next
/// [`load_provider_state`] (the panels call that at mount; it lets a relay
/// state win over the local cache exactly once), and mark the load complete
/// — which is also what keeps the legacy loader below from running when the
/// unified blob already supplied the credentials.
pub fn apply_credentials(state: AiProviderState) {
    let session_gen = crate::stores::auth_store::session_generation();
    let storage_key = active_storage_key();
    let state = migrate_legacy_state(state);
    if let Err(e) = cache_provider_state_for_key(&storage_key, &state, session_gen) {
        log::warn!("apply_credentials: failed to cache: {e}");
    }
    *pending_relay_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(PendingRelayState {
        session_gen,
        storage_key,
        state,
    });
    if dioxus::core::Runtime::try_current().is_some() {
        *AI_PROVIDER_STATE.write() = Nip78LoadState::Loaded;
    }
}

/// Core async body of [`schedule_provider_state_save_for_session`],
/// parameterized on session checks and side effects so unit tests can
/// deterministically verify that a session change before or during save aborts
/// caching, save-event emission, and NIP-78 prefs enqueue.
#[allow(clippy::too_many_arguments)]
async fn execute_scheduled_provider_state_save<
    FSession,
    FSave,
    FSaveFut,
    FCache,
    FEmit,
    FEnqueue,
    FEnqueueFut,
>(
    state: AiProviderState,
    storage_key: String,
    session_gen: u64,
    is_session_current: FSession,
    save_fn: FSave,
    cache_fn: FCache,
    emit_fn: FEmit,
    enqueue_fn: FEnqueue,
) -> bool
where
    FSession: Fn(u64, &str) -> bool,
    FSave: FnOnce(String, AiProviderState) -> FSaveFut,
    FSaveFut: std::future::Future<Output = Result<(), String>>,
    FCache: FnOnce(&str, &AiProviderState) -> Result<(), String>,
    FEmit: FnOnce(AiProviderState, Result<(), String>, u64),
    FEnqueue: FnOnce() -> FEnqueueFut,
    FEnqueueFut: std::future::Future<Output = ()>,
{
    if !is_session_current(session_gen, &storage_key) {
        return false;
    }
    let result = save_fn(storage_key.clone(), state.clone()).await;
    if !is_session_current(session_gen, &storage_key) {
        return false;
    }
    if let Err(e) = cache_fn(&storage_key, &state) {
        log::warn!("schedule_provider_state_save: failed to cache: {e}");
    }
    emit_fn(state, result, session_gen);
    enqueue_fn().await;
    true
}

/// Save a provider-state change everywhere it goes, and report the local
/// result on [`PROVIDER_STATE_SAVE_EVENT`], strictly gated on `session_gen`
/// and the active account's scoped storage key so a superseded session can
/// never write credentials into another account's storage or NIP-78 blob.
pub fn schedule_provider_state_save_for_session(state: AiProviderState, session_gen: u64) {
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let storage_key = active_storage_key();
    spawn_forever(async move {
        let _ = execute_scheduled_provider_state_save(
            state,
            storage_key,
            session_gen,
            |expected_gen, expected_key| {
                crate::stores::auth_store::session_current(expected_gen)
                    && active_storage_key() == expected_key
            },
            |key, st| async move { save_provider_state_for_key(&key, &st, session_gen).await },
            |key, st| cache_provider_state_for_key(key, st, session_gen),
            emit_provider_state_save_event,
            nostrblue_core::lifecycle::run_prefs_enqueue_main_hooks,
        )
        .await;
    });
}

/// Save a provider-state change for the current session.
pub fn schedule_provider_state_save(state: AiProviderState) {
    let session_gen = crate::stores::auth_store::session_generation();
    schedule_provider_state_save_for_session(state, session_gen);
}

fn emit_provider_state_save_event(
    snapshot: AiProviderState,
    result: Result<(), String>,
    session_gen: u64,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let event_id = PROVIDER_STATE_SAVE_EVENT_ID.fetch_add(1, Ordering::SeqCst) + 1;
    *PROVIDER_STATE_SAVE_EVENT.write() = Some(ProviderStateSaveEvent {
        event_id,
        session_gen,
        snapshot,
        result,
    });
}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod web_db {
    use crate::stores::ai_web_db;

    const STATE_KEY: &str = "state";

    pub(super) async fn clear_state() -> Result<(), String> {
        ai_web_db::open("AI provider")
            .await?
            .delete(ai_web_db::STORE_SETTINGS, STATE_KEY)
            .await
    }
}

/// Read the synchronously cached AI provider state for a specific scoped key
/// from encrypted `secure_storage`. Fails closed across accounts: never falls
/// back to the legacy unscoped global key.
fn load_cached_provider_state_for_key(storage_key: &str) -> Option<AiProviderState> {
    match crate::platform::secure_storage::lookup_secret(storage_key) {
        crate::platform::secure_storage::SecretLookup::Found(json) => {
            serde_json::from_str::<AiProviderState>(&json)
                .ok()
                .map(migrate_legacy_state)
        }
        crate::platform::secure_storage::SecretLookup::NotFound
        | crate::platform::secure_storage::SecretLookup::Error(_) => None,
    }
}

/// Read the synchronously cached AI provider state for the active account from
/// encrypted `secure_storage` (`nostr_blue_ai_provider_state_{pubkey_hex}` or
/// `nostr_blue_ai_provider_state_anonymous`).
pub fn load_cached_provider_state() -> Option<AiProviderState> {
    let storage_key = active_storage_key();
    load_cached_provider_state_for_key(&storage_key)
}

pub async fn load_provider_state() -> Result<AiProviderState, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let storage_key = active_storage_key();
    let mut state = load_cached_provider_state_for_key(&storage_key).unwrap_or_default();

    if let Some(relay_state) = take_pending_relay_state(session_gen, &storage_key) {
        log::info!("load_provider_state: merging relay state into local cache");
        state = relay_state;
        let _ = cache_provider_state_for_key(&storage_key, &state, session_gen);
    }

    if !crate::stores::auth_store::session_current(session_gen)
        || active_storage_key() != storage_key
    {
        return Ok(AiProviderState::default());
    }

    Ok(state)
}

async fn save_provider_state_for_key(
    storage_key: &str,
    state: &AiProviderState,
    expected_session_gen: u64,
) -> Result<(), String> {
    if !crate::stores::auth_store::session_current(expected_session_gen)
        || active_storage_key() != storage_key
    {
        return Err("Session changed before AI provider state could be saved".to_string());
    }
    let json = serde_json::to_string(state)
        .map_err(|e| format!("Failed to serialize AI provider state: {e}"))?;
    crate::platform::secure_storage::set_secret_async(storage_key, &json).await?;
    if !crate::stores::auth_store::session_current(expected_session_gen) {
        return Err("Session changed while saving AI provider state".to_string());
    }
    if crate::platform::secure_storage::is_distinct_from_plain_storage() {
        let _ = storage::delete(storage_key);
    }
    #[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
    {
        // Purge any legacy plaintext IndexedDB copy now that encrypted storage holds it.
        let _ = web_db::clear_state().await;
    }
    Ok(())
}

pub async fn save_provider_state(state: &AiProviderState) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let storage_key = active_storage_key();
    save_provider_state_for_key(&storage_key, state, session_gen).await
}

fn cache_provider_state_for_key(
    storage_key: &str,
    state: &AiProviderState,
    expected_session_gen: u64,
) -> Result<(), String> {
    if !crate::stores::auth_store::session_current(expected_session_gen)
        || active_storage_key() != storage_key
    {
        return Err("Session changed before AI provider state could be cached".to_string());
    }
    let json = serde_json::to_string(state)
        .map_err(|e| format!("Failed to serialize AI provider state: {e}"))?;
    crate::platform::secure_storage::set_secret(storage_key, &json)?;
    if crate::platform::secure_storage::is_distinct_from_plain_storage() {
        let _ = storage::delete(storage_key);
    }
    Ok(())
}

pub fn cache_provider_state_for_session(
    state: &AiProviderState,
    expected_session_gen: u64,
) -> Result<(), String> {
    let storage_key = active_storage_key();
    cache_provider_state_for_key(&storage_key, state, expected_session_gen)
}

pub fn cache_provider_state(state: &AiProviderState) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    cache_provider_state_for_session(state, session_gen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_base_url() {
        assert_eq!(
            normalize_base_url(" https://api.example.com/v1/ "),
            "https://api.example.com/v1"
        );
    }

    /// S8: no secret may appear in `Debug` output of any provider type.
    /// `Debug` is what reaches logs and persisted panic payloads, so this
    /// is the last line of defense for keys held in these structs.
    #[test]
    fn redacted_debug_hides_secrets() {
        const SECRETS: [&str; 5] = [
            "sk-custom-secret",
            "sk-ppq-secret",
            "sk-ppq-managed",
            "sk-routstr-secret",
            "mcp-bearer-secret",
        ];

        let custom = CustomAiProvider {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: SECRETS[0].to_string(),
            provider_kind: AiProviderKind::OpenAiCompatible,
            default_model: None,
        };
        let state = AiProviderState {
            selected_provider_id: "custom".to_string(),
            selected_model_by_provider: HashMap::new(),
            custom_providers: vec![custom],
            ppq_account: Some(PpqAccountState {
                credit_id: "credit-123".to_string(),
                api_key: SECRETS[1].to_string(),
                managed_api_key: Some(SECRETS[2].to_string()),
                active_api_key_id: Some("key-1".to_string()),
            }),
            routstr_api_key: Some(SECRETS[3].to_string()),
            routstr_base_url: None,
            ppq_options: PpqChatOptions::default(),
            pinned_models_by_provider: HashMap::new(),
            enable_brainstorm_mcp: true,
            custom_mcp_servers: vec![CustomMcpServer {
                id: "my-mcp".to_string(),
                name: "My MCP".to_string(),
                endpoint: "https://mcp.example.com".to_string(),
                bearer_token: Some(SECRETS[4].to_string()),
                enabled: true,
            }],
        };

        // Every type that can be Debug-printed, directly or nested.
        let outputs = [
            format!("{:?}", state.custom_providers[0]),
            format!("{:?}", state.ppq_account.as_ref().unwrap()),
            format!("{state:?}"),
            format!("{:#?}", state),
            format!("{:?}", ProviderStateSaveEvent {
                event_id: 1,
                session_gen: 1,
                snapshot: state.clone(),
                result: Ok(()),
            }),
        ];
        let providers = resolve_providers(&state);
        for provider in &providers {
            let direct = format!("{:?}", provider.auth);
            let nested = format!("{provider:?}");
            for (label, out) in [("auth", &direct), ("config", &nested)] {
                for secret in SECRETS {
                    assert!(
                        !out.contains(secret),
                        "{label} Debug leaked {secret}: {out}"
                    );
                }
            }
            assert!(
                direct.contains("[REDACTED]"),
                "auth Debug must show the redaction marker: {direct}"
            );
        }
        for out in &outputs {
            for secret in SECRETS {
                assert!(!out.contains(secret), "Debug leaked {secret}: {out}");
            }
            assert!(out.contains("[REDACTED]"), "Debug must show the redaction marker: {out}");
        }

        // Non-secret fields stay visible so logs remain useful.
        let state_debug = format!("{state:?}");
        for visible in ["custom", "https://example.com/v1", "credit-123", "key-1"] {
            assert!(
                state_debug.contains(visible),
                "non-secret field {visible} should remain visible: {state_debug}"
            );
        }
        // The secrets really are in the structs — the test is not vacuous.
        assert_eq!(state.custom_providers[0].api_key, SECRETS[0]);
        assert_eq!(state.routstr_api_key.as_deref(), Some(SECRETS[3]));
    }

    /// `ProviderAuth` redaction holds for every variant, including the
    /// `None`-key forms.
    #[test]
    fn redacted_debug_covers_every_provider_auth_variant() {
        let variants = [
            ProviderAuth::PpqManaged {
                api_key: Some("secret-ppq".to_string()),
            },
            ProviderAuth::Routstr {
                api_key: Some("secret-routstr".to_string()),
            },
            ProviderAuth::BearerToken("secret-bearer".to_string()),
            ProviderAuth::XApiKey("secret-xapi".to_string()),
            ProviderAuth::PpqManaged { api_key: None },
            ProviderAuth::Routstr { api_key: None },
        ];
        for (i, auth) in variants.iter().enumerate() {
            let out = format!("{auth:?}");
            assert!(!out.contains("secret-"), "variant {i} leaked: {out}");
            assert!(out.contains("[REDACTED]"), "variant {i} must redact: {out}");
        }
    }

    /// The legacy JSON shape is unchanged by the manual `Debug` impls —
    /// serde still round-trips every field, secrets included.
    #[test]
    fn redacted_debug_does_not_change_serialization() {
        let state = AiProviderState {
            selected_provider_id: PPQ_PROVIDER_ID.to_string(),
            selected_model_by_provider: HashMap::new(),
            custom_providers: vec![],
            ppq_account: None,
            routstr_api_key: Some("sk-routstr".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("sk-routstr"), "serde must still carry the key");
        let back: AiProviderState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, state);
    }

    #[test]
    fn resolves_builtin_and_custom_providers() {
        let state = AiProviderState {
            selected_provider_id: "custom".to_string(),
            selected_model_by_provider: HashMap::new(),
            custom_providers: vec![CustomAiProvider {
                id: "custom".to_string(),
                name: "Custom".to_string(),
                base_url: "https://example.com/v1".to_string(),
                api_key: "secret".to_string(),
                provider_kind: AiProviderKind::OpenAiCompatible,
                default_model: None,
            }],
            ppq_account: Some(PpqAccountState {
                credit_id: "credit-123".to_string(),
                api_key: "sk-managed".to_string(),
                managed_api_key: None,
                active_api_key_id: Some("key-1".to_string()),
            }),
            routstr_api_key: None,
            ..Default::default()
        };

        let providers = resolve_providers(&state);
        assert_eq!(providers.len(), 3);
        assert_eq!(providers[0].id, PPQ_PROVIDER_ID);
        assert_eq!(providers[1].id, ROUTSTR_PROVIDER_ID);
        assert_eq!(providers[2].id, "custom");
        assert!(matches!(
            providers[0].auth,
            ProviderAuth::PpqManaged { api_key: Some(_) }
        ));
        assert!(matches!(
            providers[1].auth,
            ProviderAuth::Routstr { api_key: None }
        ));
        assert!(matches!(providers[2].auth, ProviderAuth::BearerToken(_)));
    }

    #[test]
    fn resolves_anthropic_provider_with_x_api_key_auth() {
        let state = AiProviderState {
            selected_provider_id: "anthropic".to_string(),
            selected_model_by_provider: HashMap::new(),
            custom_providers: vec![CustomAiProvider {
                id: "anthropic".to_string(),
                name: "Anthropic".to_string(),
                base_url: "https://api.anthropic.com/v1".to_string(),
                api_key: "sk-ant-123".to_string(),
                provider_kind: AiProviderKind::Anthropic,
                default_model: None,
            }],
            ppq_account: None,
            routstr_api_key: None,
            ..Default::default()
        };

        let providers = resolve_providers(&state);
        assert_eq!(providers.len(), 3);
        assert_eq!(providers[2].id, "anthropic");
        assert!(matches!(providers[2].auth, ProviderAuth::XApiKey(_)));
        if let ProviderAuth::XApiKey(key) = &providers[2].auth {
            assert_eq!(key, "sk-ant-123");
        }
    }

    #[test]
    fn ppq_provider_requires_setup_without_key() {
        let provider = ppq_provider(None);
        assert!(provider.requires_setup());
        assert!(provider.supports_tools());
    }

    #[test]
    fn routstr_provider_requires_setup_without_key() {
        let provider = routstr_provider(None);
        assert!(provider.requires_setup());
        assert!(provider.is_builtin);
        assert_eq!(provider.id, ROUTSTR_PROVIDER_ID);
    }

    #[test]
    fn routstr_provider_with_key_does_not_require_setup() {
        let provider = routstr_provider(Some("sk-test123"));
        assert!(!provider.requires_setup());
    }

    #[test]
    fn custom_provider_supports_tools() {
        let provider = AiProviderConfig {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            base_url: "https://example.com/v1".to_string(),
            provider_kind: AiProviderKind::OpenAiCompatible,
            auth: ProviderAuth::BearerToken("secret".to_string()),
            is_builtin: false,
            default_model: None,
        };
        assert!(provider.supports_tools());
    }

    #[test]
    fn migrates_shakespeare_selection_to_feature_default() {
        let migrated = migrate_legacy_state(AiProviderState {
            selected_provider_id: "shakespeare".to_string(),
            selected_model_by_provider: HashMap::new(),
            custom_providers: vec![],
            ppq_account: None,
            routstr_api_key: None,
            ..Default::default()
        });
        assert_eq!(migrated.selected_provider_id, default_selected_provider_id());
    }

    #[test]
    fn deserializes_legacy_state_without_model_map() {
        let json = r#"{"selected_provider_id":"shakespeare","custom_providers":[]}"#;
        let state: AiProviderState = serde_json::from_str(json).unwrap();
        assert!(state.selected_model_by_provider.is_empty());
        assert!(state.enable_brainstorm_mcp);
        assert!(state.custom_mcp_servers.is_empty());
        assert_eq!(
            migrate_legacy_state(state).selected_provider_id,
            default_selected_provider_id()
        );
    }

    #[test]
    fn default_provider_selection_respects_direct_digital_payments_feature() {
        let state = AiProviderState::default();
        let resolved = resolve_providers(&state);
        #[cfg(feature = "direct_digital_payments")]
        {
            assert_eq!(state.selected_provider_id, PPQ_PROVIDER_ID);
            assert_eq!(
                resolve_active_provider(&resolved, &state).map(|p| p.id),
                Some(PPQ_PROVIDER_ID.to_string())
            );
        }
        #[cfg(not(feature = "direct_digital_payments"))]
        {
            assert!(state.selected_provider_id.is_empty());
            assert!(resolve_active_provider(&resolved, &state).is_none());

            // Once a custom BYOK provider exists, normalization and active resolution select it.
            let mut byok_state = AiProviderState {
                custom_providers: vec![CustomAiProvider {
                    id: "openai".to_string(),
                    name: "OpenAI".to_string(),
                    base_url: "https://api.openai.com/v1".to_string(),
                    api_key: "sk-test".to_string(),
                    provider_kind: AiProviderKind::OpenAiCompatible,
                    default_model: Some("gpt-4o".to_string()),
                }],
                ..Default::default()
            };
            let byok_resolved = resolve_providers(&byok_state);
            normalize_selected_provider_id(&mut byok_state, &byok_resolved);
            assert_eq!(byok_state.selected_provider_id, "openai");
            assert_eq!(
                resolve_active_provider(&byok_resolved, &byok_state).map(|p| p.id),
                Some("openai".to_string())
            );
        }
    }

    #[test]
    fn preferred_model_honors_selected_model_by_provider_before_default_and_fallback() {
        let mut state = AiProviderState::default();
        state
            .selected_model_by_provider
            .insert(ROUTSTR_PROVIDER_ID.to_string(), "anthropic/claude-3.7-sonnet".to_string());
        let routstr = routstr_provider(Some("sk-routstr"));
        assert_eq!(
            preferred_model_for_provider(&state, &routstr).as_deref(),
            Some("anthropic/claude-3.7-sonnet")
        );

        // Blank selected model falls through to provider default_model.
        let mut custom_state = AiProviderState::default();
        custom_state
            .selected_model_by_provider
            .insert("custom".to_string(), "   ".to_string());
        let custom = AiProviderConfig {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            base_url: "https://example.com/v1".to_string(),
            provider_kind: AiProviderKind::Anthropic,
            auth: ProviderAuth::XApiKey("sk-ant".to_string()),
            is_builtin: false,
            default_model: Some("claude-opus-4-20250514".to_string()),
        };
        assert_eq!(
            preferred_model_for_provider(&custom_state, &custom).as_deref(),
            Some("claude-opus-4-20250514")
        );

        // When neither selected nor default model is set, returns None and
        // provider-specific fallback avoids bare gpt-4o-mini on Routstr/Anthropic.
        assert_eq!(
            preferred_model_for_provider(&AiProviderState::default(), &routstr),
            None
        );
        assert_eq!(fallback_model_for_provider(&routstr), "openai/gpt-4o-mini");
        assert_eq!(
            fallback_model_for_provider(&custom),
            "claude-sonnet-4-20250514"
        );
        assert_eq!(fallback_model_for_provider(&ppq_provider(None)), "gpt-4o-mini");
    }

    #[test]
    fn routstr_authentication_label_respects_direct_digital_payments_feature() {
        let routstr = routstr_provider(None);
        #[cfg(feature = "direct_digital_payments")]
        assert_eq!(routstr.authentication_label(), "API Key or Cashu Token");
        #[cfg(not(feature = "direct_digital_payments"))]
        assert_eq!(routstr.authentication_label(), "API Key");
    }

    #[test]
    fn storage_key_is_strictly_scoped_per_pubkey() {
        let pk_a = "aa".repeat(32);
        let pk_b = "bb".repeat(32);
        let key_a = storage_key_for_pubkey(Some(&pk_a));
        let key_a_upper = storage_key_for_pubkey(Some(&pk_a.to_ascii_uppercase()));
        let key_b = storage_key_for_pubkey(Some(&pk_b));
        let key_anon = storage_key_for_pubkey(None);
        let key_blank = storage_key_for_pubkey(Some("   "));

        assert_eq!(key_a, format!("{STORAGE_KEY}_{pk_a}"));
        assert_eq!(key_a, key_a_upper);
        assert_eq!(key_b, format!("{STORAGE_KEY}_{pk_b}"));
        assert_ne!(key_a, key_b);
        assert_ne!(key_a, STORAGE_KEY);
        assert_eq!(key_anon, format!("{STORAGE_KEY}_anonymous"));
        assert_eq!(key_blank, key_anon);
        assert_ne!(key_a, key_anon);

        // npub normalizes to the same lowercase hex storage key.
        let key_npub = storage_key_for_pubkey(Some(
            "npub1xtscya34g58tk0z605fvr788k263gsu6cy9x0mhnm87echrgufzsevkk5s",
        ));
        assert_eq!(
            key_npub,
            format!("{STORAGE_KEY}_32e1827635450ebb3c5a7d12c1f8e7b2b514439ac10a67eef3d9fd9c5c68e245")
        );
    }

    #[test]
    fn scheduled_provider_state_save_aborts_when_session_changes_before_or_during_save() {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        struct YieldOnce(bool);
        impl std::future::Future for YieldOnce {
            type Output = ();
            fn poll(
                mut self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<()> {
                if self.0 {
                    std::task::Poll::Ready(())
                } else {
                    self.0 = true;
                    std::task::Poll::Pending
                }
            }
        }

        let state = AiProviderState {
            selected_provider_id: ROUTSTR_PROVIDER_ID.to_string(),
            routstr_api_key: Some("sk-account-a-secret".to_string()),
            ..Default::default()
        };
        let key_a = storage_key_for_pubkey(Some(&"aa".repeat(32)));

        // Case 1: Session already superseded before save starts -> zero side effects.
        let saved = Rc::new(Cell::new(false));
        let cached = Rc::new(Cell::new(false));
        let emitted = Rc::new(Cell::new(false));
        let enqueued = Rc::new(Cell::new(false));
        {
            let saved_c = saved.clone();
            let cached_c = cached.clone();
            let emitted_c = emitted.clone();
            let enqueued_c = enqueued.clone();
            let fut = execute_scheduled_provider_state_save(
                state.clone(),
                key_a.clone(),
                1,
                |_, _| false,
                move |_, _| {
                    saved_c.set(true);
                    async { Ok(()) }
                },
                move |_, _| {
                    cached_c.set(true);
                    Ok(())
                },
                move |_, _, _| emitted_c.set(true),
                move || {
                    enqueued_c.set(true);
                    async {}
                },
            );
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut fut = std::pin::pin!(fut);
            assert_eq!(fut.as_mut().poll(&mut cx), std::task::Poll::Ready(false));
        }
        assert!(!saved.get());
        assert!(!cached.get());
        assert!(!emitted.get());
        assert!(!enqueued.get());

        // Case 2: Session changes mid-await during save -> aborts cache, event emit, and NIP-78 enqueue.
        let active_gen = Rc::new(Cell::new(7u64));
        let active_key = Rc::new(RefCell::new(key_a.clone()));
        let cached = Rc::new(Cell::new(false));
        let emitted = Rc::new(Cell::new(false));
        let enqueued = Rc::new(Cell::new(false));
        {
            let active_gen_c = active_gen.clone();
            let active_key_c = active_key.clone();
            let cached_c = cached.clone();
            let emitted_c = emitted.clone();
            let enqueued_c = enqueued.clone();
            let fut = execute_scheduled_provider_state_save(
                state,
                key_a,
                7,
                move |expected_gen, expected_key| {
                    active_gen_c.get() == expected_gen && *active_key_c.borrow() == expected_key
                },
                |_, _| async {
                    YieldOnce(false).await;
                    Ok(())
                },
                move |_, _| {
                    cached_c.set(true);
                    Ok(())
                },
                move |_, _, _| emitted_c.set(true),
                move || {
                    enqueued_c.set(true);
                    async {}
                },
            );
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut fut = std::pin::pin!(fut);
            assert_eq!(fut.as_mut().poll(&mut cx), std::task::Poll::Pending);

            // Simulate in-place account switch from Account A -> Account B while save is suspended.
            active_gen.set(8);
            *active_key.borrow_mut() = storage_key_for_pubkey(Some(&"bb".repeat(32)));

            assert_eq!(fut.as_mut().poll(&mut cx), std::task::Poll::Ready(false));
        }
        assert!(!cached.get(), "superseded save must not write local cache");
        assert!(!emitted.get(), "superseded save must not emit save event");
        assert!(!enqueued.get(), "superseded save must not enqueue NIP-78 publish");
    }

    #[test]
    fn pending_relay_state_rejects_mismatched_session_or_account() {
        let key_a = storage_key_for_pubkey(Some(&"aa".repeat(32)));
        let key_b = storage_key_for_pubkey(Some(&"bb".repeat(32)));
        let state_a = AiProviderState {
            selected_provider_id: ROUTSTR_PROVIDER_ID.to_string(),
            routstr_api_key: Some("sk-secret-a".to_string()),
            ..Default::default()
        };

        *pending_relay_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(PendingRelayState {
            session_gen: 10,
            storage_key: key_a.clone(),
            state: state_a.clone(),
        });

        // Wrong account key drops and refuses to hand over Account A's relay state.
        assert_eq!(take_pending_relay_state(10, &key_b), None);

        // Matching session_gen + account key succeeds once.
        *pending_relay_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(PendingRelayState {
            session_gen: 11,
            storage_key: key_a.clone(),
            state: state_a.clone(),
        });
        assert_eq!(take_pending_relay_state(11, &key_a), Some(state_a));
        assert_eq!(take_pending_relay_state(11, &key_a), None);
    }
}
