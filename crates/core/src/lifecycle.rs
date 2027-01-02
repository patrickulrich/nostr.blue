//! Runtime lifecycle hook registries and cross-vertical service ports.
//!
//! Eliminates circular dependencies between `nostrblue-core`, `nostrblue-shared-ui`,
//! vertical crates, and the root binary shell (`account_reset`, `auth_store`,
//! `memory_trim`, `settings_store`, `user_prefs`, `blossom_payment`, `relay`).
//!
//! Vertical crates and the root shell register hooks once at startup or chunk
//! mount; `nostrblue-core` invokes registered hooks without statically importing
//! any vertical crate.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use nostr::event::EventId;
use nostr::key::PublicKey;
use nostr_blossom::client::BlossomPaymentProof;
use serde::{Deserialize, Serialize};

use crate::route_paths::RoutePath;
use crate::stores::memory_trim::TrimLevel;

/// Boxed `!Send` future matching Dioxus's single-threaded runtime on Web WASM
/// and `ScopeId::ROOT` tasks on native.
pub type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;
/// Boxed `Send` future on native (for `spawn_detached` / `tokio::spawn`) and
/// `!Send` future on `wasm32` (single-threaded JS/IndexedDB event loop).
#[cfg(not(target_arch = "wasm32"))]
pub type SendBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
#[cfg(target_arch = "wasm32")]
pub type SendBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

// ─── Helper macro for idempotent hook registries ────────────────────────

type SyncUnitHook = fn();
type SyncStrOptHook = fn(Option<&str>);
type SyncStrHook = fn(&str);
type SyncU64Hook = fn(u64);
type AsyncUnitHook = fn() -> LocalBoxFuture<'static, ()>;
type AsyncOptStringResultHook = fn(Option<String>) -> LocalBoxFuture<'static, Result<(), String>>;
type AsyncU64Hook = fn(u64) -> LocalBoxFuture<'static, ()>;
type AsyncStringSendHook = fn(String) -> SendBoxFuture<'static, ()>;
type TrimHook = fn(TrimLevel);

fn push_unique<T: Copy + Eq>(list: &Mutex<Vec<T>>, hook: T) {
    let mut guard = list.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.contains(&hook) {
        guard.push(hook);
    }
}

fn snapshot<T: Copy>(list: &Mutex<Vec<T>>) -> Vec<T> {
    list.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// ─── 1. Session Teardown, Logout & Account Reset Hooks ──────────────────

/// Runs before `supersede_session()` while the outgoing signer is still active
/// (e.g. stopping notifications/user_prefs subscriptions & flushing pending blobs).
static PRE_SUPERSEDE_HOOKS: LazyLock<Mutex<Vec<AsyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Runs after `set_read_only()` and credential deletes, right before `clear_auth()`
/// (e.g. Spark disconnect, Mostro trade monitor unregister).
static PRE_CLEAR_AUTH_HOOKS: LazyLock<Mutex<Vec<AsyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Synchronous account-state reset hooks invoked right after `clear_auth()`
/// (`reset_all_account_state(pubkey)`).
static LOGOUT_SYNC_HOOKS: LazyLock<Mutex<Vec<SyncStrOptHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Synchronous in-memory-only reset hooks (used when locking the Web vault
/// without wiping persisted credentials).
static VAULT_LOCK_HOOKS: LazyLock<Mutex<Vec<SyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Synchronous hooks invoked inside `clear_auth()` (e.g. clearing AI relay state).
static SESSION_CLEAR_HOOKS: LazyLock<Mutex<Vec<SyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Async post-logout cleanup hooks invoked after `clear_signer()`. Receives the
/// outgoing account pubkey (if any). Returns `Err` if a critical local cleanup
/// (such as AI chat clear) failed.
static POST_LOGOUT_ASYNC_HOOKS: LazyLock<Mutex<Vec<AsyncOptStringResultHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_pre_supersede_hook(hook: AsyncUnitHook) {
    push_unique(&PRE_SUPERSEDE_HOOKS, hook);
}

pub async fn run_pre_supersede_hooks() {
    for hook in snapshot(&PRE_SUPERSEDE_HOOKS) {
        hook().await;
    }
}

pub fn register_pre_clear_auth_hook(hook: AsyncUnitHook) {
    push_unique(&PRE_CLEAR_AUTH_HOOKS, hook);
}

pub async fn run_pre_clear_auth_hooks() {
    for hook in snapshot(&PRE_CLEAR_AUTH_HOOKS) {
        hook().await;
    }
}

pub fn register_logout_sync_hook(hook: SyncStrOptHook) {
    push_unique(&LOGOUT_SYNC_HOOKS, hook);
}

pub fn run_logout_sync_hooks(pubkey: Option<&str>) {
    for hook in snapshot(&LOGOUT_SYNC_HOOKS) {
        hook(pubkey);
    }
}

pub fn register_vault_lock_hook(hook: SyncUnitHook) {
    push_unique(&VAULT_LOCK_HOOKS, hook);
}

pub fn run_vault_lock_hooks() {
    for hook in snapshot(&VAULT_LOCK_HOOKS) {
        hook();
    }
}

pub fn register_session_clear_hook(hook: SyncUnitHook) {
    push_unique(&SESSION_CLEAR_HOOKS, hook);
}

pub fn run_session_clear_hooks() {
    for hook in snapshot(&SESSION_CLEAR_HOOKS) {
        hook();
    }
}

pub fn register_post_logout_async_hook(hook: AsyncOptStringResultHook) {
    push_unique(&POST_LOGOUT_ASYNC_HOOKS, hook);
}

pub async fn run_post_logout_async_hooks(pubkey: Option<String>) -> Result<(), String> {
    let mut first_err: Option<String> = None;
    for hook in snapshot(&POST_LOGOUT_ASYNC_HOOKS) {
        if let Err(e) = hook(pubkey.clone()).await
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

// ─── 2. Post-Login Warmup Hooks ─────────────────────────────────────────

/// Synchronous hooks run at the start of `run_post_login_init` (before spawning
/// the async warmup task: e.g. `user_prefs::migration::mark_load_scheduled`,
/// `onboarding::init_for_active_account`, `notifications::load_checked_at`).
static LOGIN_START_SYNC_HOOKS: LazyLock<Mutex<Vec<SyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Synchronous guard-drop hooks invoked when the post-login warmup task exits
/// (e.g. settling pending `user_prefs::migration` waiters for `generation`).
static LOGIN_SETTLE_HOOKS: LazyLock<Mutex<Vec<SyncU64Hook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Async hooks run right after `USER_RELAYS_APPLIED` flips (in parallel with
/// Blossom server fetch: e.g. `user_prefs::migration::load_preferences` +
/// opted-in wallet auto-loads). Receives the `session_generation`.
static LOGIN_POST_RELAYS_HOOKS: LazyLock<Mutex<Vec<AsyncU64Hook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Async hooks run after own NIP-51 relay lists & indexers reconcile
/// (e.g. notifications realtime sub, Mostro background trade monitor,
/// `user_prefs::sidecar` live subscriptions). Receives `session_generation`.
static LOGIN_POST_LISTS_HOOKS: LazyLock<Mutex<Vec<AsyncU64Hook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_login_start_sync_hook(hook: SyncUnitHook) {
    push_unique(&LOGIN_START_SYNC_HOOKS, hook);
}

pub fn run_login_start_sync_hooks() {
    for hook in snapshot(&LOGIN_START_SYNC_HOOKS) {
        hook();
    }
}

pub fn register_login_settle_hook(hook: SyncU64Hook) {
    push_unique(&LOGIN_SETTLE_HOOKS, hook);
}

pub fn run_login_settle_hooks(generation: u64) {
    for hook in snapshot(&LOGIN_SETTLE_HOOKS) {
        hook(generation);
    }
}

pub fn register_login_post_relays_hook(hook: AsyncU64Hook) {
    push_unique(&LOGIN_POST_RELAYS_HOOKS, hook);
}

pub async fn run_login_post_relays_hooks(generation: u64) {
    for hook in snapshot(&LOGIN_POST_RELAYS_HOOKS) {
        hook(generation).await;
    }
}

pub fn register_login_post_lists_hook(hook: AsyncU64Hook) {
    push_unique(&LOGIN_POST_LISTS_HOOKS, hook);
}

pub async fn run_login_post_lists_hooks(generation: u64) {
    for hook in snapshot(&LOGIN_POST_LISTS_HOOKS) {
        hook(generation).await;
    }
}

// ─── 3. Account Roster Removal Hooks ────────────────────────────────────

static ACCOUNT_PURGE_SYNC_HOOKS: LazyLock<Mutex<Vec<SyncStrHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static ACCOUNT_PURGE_ASYNC_HOOKS: LazyLock<Mutex<Vec<AsyncStringSendHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_account_purge_sync_hook(hook: SyncStrHook) {
    push_unique(&ACCOUNT_PURGE_SYNC_HOOKS, hook);
}

pub fn run_account_purge_sync_hooks(pubkey_hex: &str) {
    for hook in snapshot(&ACCOUNT_PURGE_SYNC_HOOKS) {
        hook(pubkey_hex);
    }
}

pub fn register_account_purge_async_hook(hook: AsyncStringSendHook) {
    push_unique(&ACCOUNT_PURGE_ASYNC_HOOKS, hook);
}

pub async fn run_account_purge_async_hooks(pubkey_hex: String) {
    for hook in snapshot(&ACCOUNT_PURGE_ASYNC_HOOKS) {
        hook(pubkey_hex.clone()).await;
    }
}

// ─── 4. Memory Pressure Trim Hooks ──────────────────────────────────────

static MEMORY_TRIM_HOOKS: LazyLock<Mutex<Vec<TrimHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_memory_trim_hook(hook: TrimHook) {
    push_unique(&MEMORY_TRIM_HOOKS, hook);
}

pub fn run_memory_trim_hooks(level: TrimLevel) {
    for hook in snapshot(&MEMORY_TRIM_HOOKS) {
        hook(level);
    }
}

// ─── 5. Proxy Change & Prefs Persistence Hooks ──────────────────────────

static PROXY_CHANGE_HOOKS: LazyLock<Mutex<Vec<AsyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Monotonic generation bumped whenever the Unified Funding Key is created,
/// upgraded (12w -> 24w), or replaced so active wallet engines cleanly re-key.
pub static FUNDS_KEY_GENERATION: GlobalSignal<u64> = Signal::global(|| 0);

static FUNDS_KEY_CHANGED_HOOKS: LazyLock<Mutex<Vec<AsyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_vertical_funds_key_changed_hook(hook: AsyncUnitHook) {
    push_unique(&FUNDS_KEY_CHANGED_HOOKS, hook);
}

pub async fn run_vertical_funds_key_changed_hooks() {
    if dioxus::core::Runtime::try_current().is_some() {
        let next = FUNDS_KEY_GENERATION.peek().wrapping_add(1);
        *FUNDS_KEY_GENERATION.write() = next;
    }
    for hook in snapshot(&FUNDS_KEY_CHANGED_HOOKS) {
        hook().await;
    }
}

static PREFS_CACHE_SNAPSHOT_HOOKS: LazyLock<Mutex<Vec<SyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

static PREFS_ENQUEUE_MAIN_HOOKS: LazyLock<Mutex<Vec<AsyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

type AsyncResultUnitHook = fn() -> LocalBoxFuture<'static, Result<(), String>>;

static PREFS_PUBLISH_NOW_HOOK: LazyLock<Mutex<Option<AsyncResultUnitHook>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_proxy_change_hook(hook: AsyncUnitHook) {
    push_unique(&PROXY_CHANGE_HOOKS, hook);
}

pub async fn run_proxy_change_hooks() {
    for hook in snapshot(&PROXY_CHANGE_HOOKS) {
        hook().await;
    }
}

pub fn register_prefs_cache_snapshot_hook(hook: SyncUnitHook) {
    push_unique(&PREFS_CACHE_SNAPSHOT_HOOKS, hook);
}

pub fn run_prefs_cache_snapshot_hooks() {
    for hook in snapshot(&PREFS_CACHE_SNAPSHOT_HOOKS) {
        hook();
    }
}

pub fn register_prefs_enqueue_main_hook(hook: AsyncUnitHook) {
    push_unique(&PREFS_ENQUEUE_MAIN_HOOKS, hook);
}

pub async fn run_prefs_enqueue_main_hooks() {
    for hook in snapshot(&PREFS_ENQUEUE_MAIN_HOOKS) {
        hook().await;
    }
}

pub fn register_prefs_publish_now_hook(hook: AsyncResultUnitHook) {
    *PREFS_PUBLISH_NOW_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub async fn run_prefs_publish_now_hook() -> Result<(), String> {
    let hook = *PREFS_PUBLISH_NOW_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(f) => f().await,
        None => Ok(()),
    }
}

// ─── 6. Event Purge, Gift-Wrap Outcome & Cashu Reclaim Hooks ────────────

type DeletedEventsHook = fn(&[EventId], &PublicKey);
type VanishedAuthorHook = fn(&PublicKey, u64);
type GiftWrapOutcomeHook =
    fn(EventId, String, bool, bool, Vec<String>, Option<String>, u64);
type MarmotGroupSendOutcomeHook = fn(String, String, bool, Option<String>, u64);
type CashuReclaimHook = fn(BlossomPaymentProof) -> LocalBoxFuture<'static, ()>;
type CashuBlossomPayHook = fn(
    Vec<String>,
    u64,
    Option<nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest>,
) -> LocalBoxFuture<'static, Result<BlossomPaymentProof, String>>;

static DELETED_EVENTS_HOOKS: LazyLock<Mutex<Vec<DeletedEventsHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static VANISHED_AUTHOR_HOOKS: LazyLock<Mutex<Vec<VanishedAuthorHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static GIFT_WRAP_OUTCOME_HOOKS: LazyLock<Mutex<Vec<GiftWrapOutcomeHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static MARMOT_GROUP_SEND_OUTCOME_HOOKS: LazyLock<Mutex<Vec<MarmotGroupSendOutcomeHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static CASHU_RECLAIM_HOOK: LazyLock<Mutex<Option<CashuReclaimHook>>> =
    LazyLock::new(|| Mutex::new(None));
static CASHU_BLOSSOM_PAY_HOOK: LazyLock<Mutex<Option<CashuBlossomPayHook>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_deleted_events_hook(hook: DeletedEventsHook) {
    push_unique(&DELETED_EVENTS_HOOKS, hook);
}

pub fn notify_deleted_events(ids: &[EventId], author: &PublicKey) {
    for hook in snapshot(&DELETED_EVENTS_HOOKS) {
        hook(ids, author);
    }
}

pub fn register_vanished_author_hook(hook: VanishedAuthorHook) {
    push_unique(&VANISHED_AUTHOR_HOOKS, hook);
}

pub fn notify_vanished_author(author: &PublicKey, vanished_secs: u64) {
    for hook in snapshot(&VANISHED_AUTHOR_HOOKS) {
        hook(author, vanished_secs);
    }
}

pub fn register_gift_wrap_outcome_hook(hook: GiftWrapOutcomeHook) {
    push_unique(&GIFT_WRAP_OUTCOME_HOOKS, hook);
}

pub fn notify_gift_wrap_outcome(
    rumor_id: EventId,
    event_id: String,
    is_recipient_wrap: bool,
    succeeded: bool,
    accepted_relays: Vec<String>,
    error: Option<String>,
    session_gen: u64,
) {
    for hook in snapshot(&GIFT_WRAP_OUTCOME_HOOKS) {
        hook(
            rumor_id,
            event_id.clone(),
            is_recipient_wrap,
            succeeded,
            accepted_relays.clone(),
            error.clone(),
            session_gen,
        );
    }
}

pub fn register_marmot_group_send_outcome_hook(hook: MarmotGroupSendOutcomeHook) {
    push_unique(&MARMOT_GROUP_SEND_OUTCOME_HOOKS, hook);
}

pub fn notify_marmot_group_send_outcome(
    group_id: String,
    send_id: String,
    succeeded: bool,
    error: Option<String>,
    session_gen: u64,
) {
    for hook in snapshot(&MARMOT_GROUP_SEND_OUTCOME_HOOKS) {
        hook(
            group_id.clone(),
            send_id.clone(),
            succeeded,
            error.clone(),
            session_gen,
        );
    }
}

pub fn register_cashu_reclaim_hook(hook: CashuReclaimHook) {
    *CASHU_RECLAIM_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub async fn reclaim_cashu_proof(proof: BlossomPaymentProof) {
    let hook = *CASHU_RECLAIM_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = hook {
        f(proof).await;
    }
}

pub fn register_cashu_blossom_pay_hook(hook: CashuBlossomPayHook) {
    *CASHU_BLOSSOM_PAY_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub async fn pay_blossom_cashu(
    mints: Vec<String>,
    amount: u64,
    nut10: Option<nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest>,
) -> Result<BlossomPaymentProof, String> {
    let hook = *CASHU_BLOSSOM_PAY_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(f) => f(mints, amount, nut10).await,
        None => Err("Cashu wallet payment handler is not available".to_string()),
    }
}

// ─── 7. Specialty Relay URL Providers (Mostro / Chess / Nests) ──────────

type RelayUrlsProvider = fn() -> Vec<String>;
type ActiveRoomRelaysProvider = fn() -> HashSet<String>;

static P2P_RELAYS_PROVIDER: LazyLock<Mutex<Option<RelayUrlsProvider>>> =
    LazyLock::new(|| Mutex::new(None));
static CHESS_RELAYS_PROVIDER: LazyLock<Mutex<Option<RelayUrlsProvider>>> =
    LazyLock::new(|| Mutex::new(None));
static ROOM_RELAYS_PROVIDER: LazyLock<Mutex<Option<ActiveRoomRelaysProvider>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_p2p_relays_provider(provider: RelayUrlsProvider) {
    *P2P_RELAYS_PROVIDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(provider);
}

pub fn p2p_relay_urls() -> Option<Vec<String>> {
    let provider = *P2P_RELAYS_PROVIDER.lock().unwrap_or_else(|e| e.into_inner());
    provider.map(|f| f()).filter(|v| !v.is_empty())
}

pub fn register_chess_relays_provider(provider: RelayUrlsProvider) {
    *CHESS_RELAYS_PROVIDER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(provider);
}

pub fn chess_relay_urls() -> Vec<String> {
    let provider = *CHESS_RELAYS_PROVIDER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    provider.map(|f| f()).unwrap_or_default()
}

pub fn register_room_relays_provider(provider: ActiveRoomRelaysProvider) {
    *ROOM_RELAYS_PROVIDER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(provider);
}

pub fn active_room_relay_urls() -> HashSet<String> {
    let provider = *ROOM_RELAYS_PROVIDER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    provider.map(|f| f()).unwrap_or_default()
}

// ─── 8. Cross-Vertical Service Ports ────────────────────────────────────

/// Metadata classifying the audio source for playback auto-advance & highlighting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AudioSourceMeta {
    #[default]
    Generic,
    Bible {
        translation: String,
        book: String,
        chapter: u32,
        reader: String,
    },
    Quran {
        surah: u32,
        ayah: u32,
        reciter: String,
    },
}

/// Chapter or verse timing marker fed into the global audio player.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaybackMarker {
    pub start_time: f64,
    pub title: String,
    pub img: Option<String>,
    pub url: Option<String>,
    pub is_verse: bool,
}

/// Lightweight playback request allowing non-audio verticals (e.g.
/// `crates/faith` Bible/Quran audio, `crates/nests`, `downloads`) to drive the
/// global audio player without statically importing `crates/audio`.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioTrackRequest {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub audio_url: String,
    pub cover_url: Option<String>,
    pub duration_secs: Option<f64>,
    pub source_label: Option<String>,
    pub source: AudioSourceMeta,
    pub is_podcast: bool,
    pub stop_at_end: bool,
}

/// Reactive field-granular snapshot of global audio playback mirrored by
/// `music_player` so verticals like `crates/faith` can highlight the active
/// verse/ayah and auto-advance chapters without importing `crates/audio` or
/// subscribing root views to 4 Hz `current_time` ticks.
#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct PlaybackSnapshot {
    pub current_track_id: Option<String>,
    pub current_source: AudioSourceMeta,
    pub is_playing: bool,
    pub is_buffering: bool,
    pub current_time: f64,
    pub duration: f64,
}

pub static PLAYBACK_SNAPSHOT: GlobalStore<PlaybackSnapshot> =
    Global::new(PlaybackSnapshot::default);

pub trait PlaybackCommandPort: Send + Sync {
    fn play_track(&self, req: AudioTrackRequest);
    fn play_track_at(
        &self,
        req: AudioTrackRequest,
        queue: Option<Vec<AudioTrackRequest>>,
        start_index: Option<usize>,
        start_secs: f64,
    );
    fn play_or_toggle(
        &self,
        req: AudioTrackRequest,
        queue: Option<Vec<AudioTrackRequest>>,
        start_index: Option<usize>,
    );
    fn play_track_with_queue(
        &self,
        req: AudioTrackRequest,
        queue: Option<Vec<AudioTrackRequest>>,
        start_index: Option<usize>,
    );
    fn append_to_queue(&self, tracks: Vec<AudioTrackRequest>);
    fn set_active_markers(&self, track_id: String, markers: Vec<PlaybackMarker>);
    fn set_stop_at_end(&self, stop_at_end: bool);
    fn pause(&self);
    fn toggle_play_pause(&self);
    fn seek_to(&self, position_secs: f64);
    fn is_playing_id(&self, id: &str) -> bool;
}

static PLAYBACK_PORT: LazyLock<Mutex<Option<Arc<dyn PlaybackCommandPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_playback_port(port: Arc<dyn PlaybackCommandPort>) {
    *PLAYBACK_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn playback_port() -> Option<Arc<dyn PlaybackCommandPort>> {
    PLAYBACK_PORT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Category of surface supplying contextual grounding to AI Chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiContextKind {
    Note,
    Article,
    Bible,
    Quran,
    WebBookmark,
    Poll,
    Weather,
    CodeRepo,
    CodeFile,
    CodePullRequest,
    CodeIssue,
    CodeSnippet,
    Spec,
    Wiki,
    Publication,
    Highlight,
    Game,
    Product,
    Custom,
}

impl AiContextKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "Nostr Note",
            Self::Article => "Article",
            Self::Bible => "Bible",
            Self::Quran => "Quran",
            Self::WebBookmark => "Web Bookmark",
            Self::Poll => "Poll",
            Self::Weather => "Weather",
            Self::CodeRepo => "Repository",
            Self::CodeFile => "Source File",
            Self::CodePullRequest => "Pull Request",
            Self::CodeIssue => "Issue",
            Self::CodeSnippet => "Code Snippet",
            Self::Spec => "Protocol Spec",
            Self::Wiki => "Wiki Article",
            Self::Publication => "Publication",
            Self::Highlight => "Highlight",
            Self::Game => "Game",
            Self::Product => "Product Listing",
            Self::Custom => "Context",
        }
    }
}

/// A 1-tap contextual prompt chip offered inside `QuickAiDrawer` and pinned
/// context cards in `/ai-chat`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AiQuickPrompt {
    pub label: String,
    pub prompt: String,
}

impl AiQuickPrompt {
    pub fn new(label: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            prompt: prompt.into(),
        }
    }
}

/// Zero-`Route` structured cross-app AI handoff payload.
#[derive(Clone, Debug, PartialEq)]
pub struct QuickAiPayload {
    pub kind: AiContextKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub excerpt: String,
    pub system_context: String,
    pub source_path: Option<RoutePath>,
    pub suggested_prompts: Vec<AiQuickPrompt>,
    pub auto_prompt: Option<String>,
}

type QuickAiOpener = fn(QuickAiPayload);

static QUICK_AI_OPENER: LazyLock<Mutex<Option<QuickAiOpener>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_quick_ai_opener(opener: QuickAiOpener) {
    *QUICK_AI_OPENER.lock().unwrap_or_else(|e| e.into_inner()) = Some(opener);
}

/// Active context displayed in the global lazy `QuickAiDrawer`.
/// Lives in `nostrblue-core` so core UI surfaces (`NoteCard`, `PollCard`,
/// `Layout`, back navigation) can open/observe Quick AI without statically
/// linking `nostrblue-ai-chat` into `main.wasm`.
pub static ACTIVE_QUICK_AI_CONTEXT: GlobalSignal<Option<QuickAiPayload>> =
    Signal::global(|| None);

pub fn open_quick_ai_payload(payload: QuickAiPayload) {
    *ACTIVE_QUICK_AI_CONTEXT.write() = Some(payload);
    let opener = *QUICK_AI_OPENER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = opener {
        // Legacy callback hook (if registered); primary path writes
        // `ACTIVE_QUICK_AI_CONTEXT` directly so `Layout` can lazy-load
        // `QuickAiDrawer` even before `nostrblue-ai-chat` mounts.
        let _ = f;
    }
}

pub fn close_quick_ai_payload() {
    *ACTIVE_QUICK_AI_CONTEXT.write() = None;
}

/// Lightweight AI prompt port allowing non-AI verticals (e.g. Recipe Kitchen,
/// scripture/code/wiki quick-AI drawers) to invoke AI chat without importing
/// `crates/ai-chat`.
#[derive(Clone, Debug, PartialEq)]
pub struct AiPromptRequest {
    pub system_prompt: Option<String>,
    pub user_prompt: String,
    pub context_label: Option<String>,
}

pub trait AiClientPort: Send + Sync {
    fn is_configured(&self) -> bool;
    fn complete(&self, req: AiPromptRequest) -> LocalBoxFuture<'static, Result<String, String>>;
    fn open_quick_drawer(&self, context_title: String, initial_prompt: String);
}

static AI_CLIENT_PORT: LazyLock<Mutex<Option<Arc<dyn AiClientPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_ai_client_port(port: Arc<dyn AiClientPort>) {
    *AI_CLIENT_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn ai_client_port() -> Option<Arc<dyn AiClientPort>> {
    AI_CLIENT_PORT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Payment coordinator port allowing `crates/shop`, `crates/mostro-ui`, and
/// `crates/shared-ui` to execute payments without statically importing
/// `crates/wallets-ui` (Cashu/Scruple/BCH/Spark).
#[derive(Clone, Debug, PartialEq)]
pub struct PayBolt11Request {
    pub invoice: String,
    pub expected_sats: Option<u64>,
    pub preferred_rail: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PayBolt11Outcome {
    pub rail_id: String,
    pub preimage: Option<String>,
    pub fee_sats: Option<u64>,
}

pub trait PaymentCoordinatorPort: Send + Sync {
    fn has_any_ready_lightning_rail(&self) -> bool;
    fn pay_bolt11(
        &self,
        req: PayBolt11Request,
    ) -> LocalBoxFuture<'static, Result<PayBolt11Outcome, String>>;
}

static PAYMENT_COORDINATOR_PORT: LazyLock<Mutex<Option<Arc<dyn PaymentCoordinatorPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_payment_coordinator_port(port: Arc<dyn PaymentCoordinatorPort>) {
    *PAYMENT_COORDINATOR_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn payment_coordinator_port() -> Option<Arc<dyn PaymentCoordinatorPort>> {
    PAYMENT_COORDINATOR_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Optional Scruple settlement port for marketplace orders (`crates/shop` →
/// `crates/wallets-ui`) without static wallet imports.
pub trait ScrupleSettlementPort: Send + Sync {
    fn is_wallet_ready(&self) -> bool;
    fn pay_scruple_uri(&self, uri: String) -> LocalBoxFuture<'static, Result<String, String>>;
}

static SCRUPLE_SETTLEMENT_PORT: LazyLock<Mutex<Option<Arc<dyn ScrupleSettlementPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_scruple_settlement_port(port: Arc<dyn ScrupleSettlementPort>) {
    *SCRUPLE_SETTLEMENT_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn scruple_settlement_port() -> Option<Arc<dyn ScrupleSettlementPort>> {
    SCRUPLE_SETTLEMENT_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Read-only channel metadata query port (`crates/video-live` → `crates/social-spaces`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelSummary {
    pub channel_id: String,
    pub name: String,
    pub about: Option<String>,
    pub picture: Option<String>,
}

pub trait ChannelQueryPort: Send + Sync {
    fn lookup_channel(&self, channel_id: &str) -> Option<ChannelSummary>;
}

static CHANNEL_QUERY_PORT: LazyLock<Mutex<Option<Arc<dyn ChannelQueryPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_channel_query_port(port: Arc<dyn ChannelQueryPort>) {
    *CHANNEL_QUERY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn channel_query_port() -> Option<Arc<dyn ChannelQueryPort>> {
    CHANNEL_QUERY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Read-only NIP-29 group metadata query port (`crates/events-places` → `crates/social-spaces`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSummary {
    pub id: String,
    pub relay_url: String,
    pub name: Option<String>,
    pub picture: Option<String>,
}

pub trait GroupQueryPort: Send + Sync {
    fn fetch_user_groups(&self) -> LocalBoxFuture<'static, Result<Vec<GroupSummary>, String>>;
}

static GROUP_QUERY_PORT: LazyLock<Mutex<Option<Arc<dyn GroupQueryPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_group_query_port(port: Arc<dyn GroupQueryPort>) {
    *GROUP_QUERY_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn group_query_port() -> Option<Arc<dyn GroupQueryPort>> {
    GROUP_QUERY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Minimal Cashu ecash port for `crates/ai-chat` (Routstr 1-click top-ups &
/// refund claims) without importing `crates/wallets-ui` or `cdk`.
pub trait CashuEcashPort: Send + Sync {
    fn get_mints_with_balances(&self) -> Vec<(String, u64)>;
    fn send_tokens(
        &self,
        mint: String,
        amount: u64,
    ) -> LocalBoxFuture<'static, Result<String, String>>;
    fn receive_tokens(&self, token: String) -> LocalBoxFuture<'static, Result<u64, String>>;
}

static CASHU_ECASH_PORT: LazyLock<Mutex<Option<Arc<dyn CashuEcashPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_cashu_ecash_port(port: Arc<dyn CashuEcashPort>) {
    *CASHU_ECASH_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn cashu_ecash_port() -> Option<Arc<dyn CashuEcashPort>> {
    CASHU_ECASH_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Summary returned by [`BtcOnChainPort::preview_onchain_send`] for `PreSendReviewModal`
/// and `FEE_ABOVE_PREVIEW` fee-spike verification inside `ZapModal`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BtcOnChainSendPreview {
    pub plan_id: String,
    pub mode: crate::stores::ui::settings_store::OnchainBtcWalletMode,
    pub total_input_sats: u64,
    pub recipient_total_sats: u64,
    pub change_sats: u64,
    pub fee_sats: u64,
    pub vbytes: u64,
    pub effective_fee_rate: f64,
    pub absorbed_dust_sats: u64,
    pub uses_silent_payment: bool,
    pub unsigned_psbt_base64: Option<String>,
}

/// Outcome returned by [`BtcOnChainPort::execute_onchain_send`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtcOnChainSendOutcome {
    pub txid: String,
    pub ambiguous: bool,
    pub fee_sats: u64,
    pub recipient_total_sats: u64,
    pub uses_silent_payment: bool,
}

/// Live fee tier recommendations (sat/vB) from the configured Esplora endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BtcFeeTiers {
    pub slow_sat_vb: f64,
    pub normal_sat_vb: f64,
    pub fast_sat_vb: f64,
}

impl Default for BtcFeeTiers {
    fn default() -> Self {
        Self {
            slow_sat_vb: 2.0,
            normal_sat_vb: 6.0,
            fast_sat_vb: 15.0,
        }
    }
}

/// Minimal Bitcoin L1 On-Chain wallet port implemented by `crates/wallets-ui`
/// (strictly excluded from `playstore` & `main.wasm`) so `ZapModal` can preview
/// and execute Funding Key SegWit (default) or NIP-BC Taproot on-chain zaps
/// without statically linking `nostrblue-wallets-ui` or `nostrblue-btc`.
pub trait BtcOnChainPort: Send + Sync {
    fn balances(&self) -> (Option<u64>, Option<u64>);
    fn active_mode(&self) -> crate::stores::ui::settings_store::OnchainBtcWalletMode;
    fn fetch_fee_tiers(&self) -> LocalBoxFuture<'static, Result<BtcFeeTiers, String>>;
    fn preview_onchain_send(
        &self,
        mode: crate::stores::ui::settings_store::OnchainBtcWalletMode,
        outputs: Vec<(String, u64)>,
        fee_rate_sat_vb: f64,
    ) -> LocalBoxFuture<'static, Result<BtcOnChainSendPreview, String>>;
    fn execute_onchain_send(
        &self,
        mode: crate::stores::ui::settings_store::OnchainBtcWalletMode,
        outputs: Vec<(String, u64)>,
        fee_rate_sat_vb: f64,
        approved_max_fee_sats: u64,
    ) -> LocalBoxFuture<'static, Result<BtcOnChainSendOutcome, String>>;
}

static BTC_ONCHAIN_PORT: LazyLock<Mutex<Option<Arc<dyn BtcOnChainPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_btc_onchain_port(port: Arc<dyn BtcOnChainPort>) {
    *BTC_ONCHAIN_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn btc_onchain_port() -> Option<Arc<dyn BtcOnChainPort>> {
    BTC_ONCHAIN_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Receipt returned by [`CashuBolt12PayPort::pay_bolt12_non_zap`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashuBolt12PayReceipt {
    pub preimage: Option<String>,
    pub amount_sats: u64,
    pub fee_paid_sats: u64,
}

/// Minimal Cashu NUT-25 plain BOLT12 `NonZap` payment port implemented by
/// `crates/wallets-ui` so `ZapModal` can pay `lno1…` offers via Cashu without
/// statically importing `crates/wallets-ui` into `main.wasm`.
pub trait CashuBolt12PayPort: Send + Sync {
    fn has_spendable_balance(&self) -> bool;
    fn pay_bolt12_non_zap(
        &self,
        offer: String,
        amount_msat: Option<u64>,
    ) -> LocalBoxFuture<'static, Result<CashuBolt12PayReceipt, String>>;
}

static CASHU_BOLT12_PAY_PORT: LazyLock<Mutex<Option<Arc<dyn CashuBolt12PayPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_cashu_bolt12_pay_port(port: Arc<dyn CashuBolt12PayPort>) {
    *CASHU_BOLT12_PAY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn cashu_bolt12_pay_port() -> Option<Arc<dyn CashuBolt12PayPort>> {
    CASHU_BOLT12_PAY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Host-implemented Nostr search, engagement aggregation, and attestation
/// queries consumed by `crates/ai-chat`'s `ai_tools` without importing root
/// search/aggregation/attestation stores.
pub trait AiNostrToolsHostPort: Send + Sync {
    fn fetch_interaction_counts(
        &self,
        event_id: EventId,
        timeout_secs: u64,
    ) -> LocalBoxFuture<'static, Result<serde_json::Value, String>>;
    fn prime_zap_recipient_pubkeys(
        &self,
        pubkeys: Vec<PublicKey>,
    ) -> LocalBoxFuture<'static, ()>;
    fn search_notes(
        &self,
        query: String,
        limit: usize,
    ) -> LocalBoxFuture<'static, Result<serde_json::Value, String>>;
    fn search_profiles(
        &self,
        query: String,
        limit: usize,
    ) -> LocalBoxFuture<'static, Result<serde_json::Value, String>>;
    fn fetch_attestations(
        &self,
        assertion_ref: nostrblue_protocol::attestations::AssertionRef,
    ) -> LocalBoxFuture<'static, Result<serde_json::Value, String>>;
    fn resolve_trusted_attestors(
        &self,
        pubkey_hex: String,
        assertion_kind: u16,
    ) -> LocalBoxFuture<'static, Result<serde_json::Value, String>>;
}

static AI_NOSTR_TOOLS_HOST_PORT: LazyLock<Mutex<Option<Arc<dyn AiNostrToolsHostPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_ai_nostr_tools_host_port(port: Arc<dyn AiNostrToolsHostPort>) {
    *AI_NOSTR_TOOLS_HOST_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn ai_nostr_tools_host_port() -> Option<Arc<dyn AiNostrToolsHostPort>> {
    AI_NOSTR_TOOLS_HOST_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 9. DM Actions & Marketplace Multi-Asset Settlement Ports ───────────

/// Lightweight DM handoff & inbox-relay lookup port for vertical crates
/// (`crates/shop`, `crates/mostro-ui`, etc.) without importing root `stores::dms`.
pub trait DmsActionPort: Send + Sync {
    fn open_conversation_with(&self, pubkey: String);
    fn get_dm_draft_peek(&self, pubkey: &str) -> String;
    fn set_dm_draft(&self, pubkey: &str, draft: String);
    fn inbox_relay_urls_for(&self, pubkey: PublicKey) -> LocalBoxFuture<'static, Vec<String>>;
    fn send_dm(
        &self,
        recipient_pubkey: String,
        content: String,
    ) -> LocalBoxFuture<'static, Result<String, String>>;
}

static DMS_ACTION_PORT: LazyLock<Mutex<Option<Arc<dyn DmsActionPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_dms_action_port(port: Arc<dyn DmsActionPort>) {
    *DMS_ACTION_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn dms_action_port() -> Option<Arc<dyn DmsActionPort>> {
    DMS_ACTION_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Recipient Cashu NIP-61 nutzap target discovered at marketplace checkout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CashuNutzapTarget {
    pub sat_mints: Vec<String>,
    pub p2pk_pubkey: Option<String>,
}

/// Recipient Scruple tip/checkout config discovered at marketplace checkout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrupleRecipientTipInfo {
    pub federations: Vec<(String, String)>,
    pub active_sqisign_pk: Option<String>,
}

/// Merchant's own local Scruple wallet capabilities for issuing order invoices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrupleMerchantWalletInfo {
    pub federations: Vec<(String, String)>,
    pub tip_sqisign_pk: Option<String>,
    pub current_l1_address: Option<String>,
    pub has_scruplepay_connector: bool,
}

/// Result of verifying an on-chain Bitcoin Cash payment on Fulcrum.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BchPaymentVerification {
    pub paid_sats: u64,
    pub confirmations: u32,
    pub confirmed: bool,
    pub double_spend_detected: bool,
    pub spv_merkle_verified: bool,
}

/// Detailed result of verifying an on-chain Scruple L1 payment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrupleL1Verification {
    pub paid_grains: u64,
    pub confirmations: u32,
    pub double_spend_detected: bool,
    pub spv_merkle_verified: bool,
}

/// Multi-asset wallet settlement & verification port for `crates/shop`.
///
/// Decouples marketplace UI/stores from `cdk`, `nostrblue-bch`, `nostrblue-scruple`,
/// and `nostrblue-spark` so `crates/shop` compiles cleanly across `playstore`,
/// `mobile`, `desktop`, and `web` without any wallet crate dependencies.
pub trait ShopWalletSettlementPort: Send + Sync {
    // Cashu
    fn fetch_recipient_nutzap_target(
        &self,
        pubkey: String,
    ) -> LocalBoxFuture<'static, Option<CashuNutzapTarget>>;
    fn get_own_cashu_mints(&self) -> Vec<String>;
    fn create_cashu_mint_quote(
        &self,
        mint_url: String,
        amount_sats: u64,
        memo: Option<String>,
    ) -> LocalBoxFuture<'static, Result<String, String>>;
    fn validate_and_claim_seller_cashu_token(
        &self,
        token: String,
        expected_sats: u64,
    ) -> LocalBoxFuture<'static, Result<u64, String>>;

    // Bitcoin Cash
    fn is_bch_wallet_ready(&self) -> bool;
    fn allocate_bch_receive_address(&self) -> LocalBoxFuture<'static, Result<String, String>>;
    fn all_own_bch_receive_addresses(&self) -> Vec<String>;
    fn fetch_recipient_bch_address(
        &self,
        pubkey: String,
    ) -> LocalBoxFuture<'static, Option<String>>;
    fn verify_bch_payment(
        &self,
        txid: String,
        addrs: Vec<String>,
        expected_sats: u64,
        min_ts: Option<u64>,
        require_spv_if_confirmed: bool,
    ) -> LocalBoxFuture<'static, Result<BchPaymentVerification, String>>;

    // Spark
    fn is_spark_wallet_ready(&self) -> bool {
        false
    }

    // Scruple
    fn is_scruple_wallet_ready(&self) -> bool;
    fn merchant_scruple_wallet_info(&self) -> Option<ScrupleMerchantWalletInfo>;
    fn fetch_recipient_scruple_tip_info(
        &self,
        pubkey: String,
    ) -> LocalBoxFuture<'static, Option<ScrupleRecipientTipInfo>>;
    fn create_merchant_scruplepay_invoice(
        &self,
        order_id: String,
        amount_grains: u64,
        memo: String,
    ) -> LocalBoxFuture<'static, Result<(String, String), String>>;
    fn extract_scruple_token_nullifiers_offline(&self, token: &str) -> Vec<String>;
    fn receive_scruple_ecash_for_settlement(
        &self,
        token: String,
        expected_grains: u64,
        accepted_feds: Vec<String>,
        excluded_nullifiers: Vec<String>,
    ) -> LocalBoxFuture<'static, Result<u64, String>>;
    fn verify_scruple_l1_payment(
        &self,
        txid: String,
        addr: String,
        expected_grains: u64,
        min_ts: Option<i64>,
        excluded_txids: Vec<String>,
    ) -> LocalBoxFuture<'static, Result<Option<(u64, bool)>, String>>;
    fn verify_scruple_l1_payment_detailed(
        &self,
        txid: String,
        addr: String,
        expected_grains: u64,
        min_ts: Option<i64>,
        excluded_txids: Vec<String>,
    ) -> LocalBoxFuture<'static, Result<Option<ScrupleL1Verification>, String>>;
}

static SHOP_WALLET_SETTLEMENT_PORT: LazyLock<Mutex<Option<Arc<dyn ShopWalletSettlementPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_shop_wallet_settlement_port(port: Arc<dyn ShopWalletSettlementPort>) {
    *SHOP_WALLET_SETTLEMENT_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn shop_wallet_settlement_port() -> Option<Arc<dyn ShopWalletSettlementPort>> {
    SHOP_WALLET_SETTLEMENT_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 10. Engagement, Feed Cache & Search Port (KB / Audio / Video / Social) ──

/// Monotonic revision bumped whenever root's `OPTIMISTIC_FEED_INSERTS` receives
/// a new local event so vertical feeds (`crates/knowledge-base`, etc.) react
/// without statically importing `crate::feeds::cache`.
pub static OPTIMISTIC_FEED_REV: GlobalSignal<u64> = Signal::global(|| 0);

pub fn bump_optimistic_feed_rev() {
    if dioxus::core::Runtime::try_current().is_some() {
        let next = OPTIMISTIC_FEED_REV.peek().wrapping_add(1);
        *OPTIMISTIC_FEED_REV.write() = next;
    }
}

/// Verified NIP-57 zap summary returned across the `EngagementPort` boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedZapSummary {
    pub amount_sats: u64,
    pub amount_msats: u64,
    pub sender: Option<PublicKey>,
    pub recipient: Option<PublicKey>,
    pub comment: Option<String>,
}

/// Scope identifier for cached article feeds stored in root `feeds::cache`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArticleFeedCacheScope {
    Following { pubkey: String },
    Global { wot_only: bool },
}

impl ArticleFeedCacheScope {
    pub fn to_string_key(&self) -> String {
        match self {
            Self::Following { pubkey } => format!("articles:{pubkey}"),
            Self::Global { wot_only: false } => "articles_global".to_string(),
            Self::Global { wot_only: true } => "articles_global:wot".to_string(),
        }
    }
}

/// Cache scope for Video & Verts feeds persisted via `feeds::cache`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoFeedCacheScope {
    VideosFollowing { pubkey: String },
    VideosGlobal { wot_only: bool },
    VertsFollowing { pubkey: String },
    VertsGlobal { wot_only: bool },
}

/// Host-implemented engagement aggregation, verified zap checks, feed
/// caching/optimistic inserts, article search, and user-interest lookup.
pub trait EngagementPort: Send + Sync {
    fn fetch_interaction_counts_batch(
        &self,
        event_ids: Vec<EventId>,
        timeout_secs: u64,
    ) -> LocalBoxFuture<
        'static,
        Result<std::collections::HashMap<String, crate::services::interaction_counts::InteractionCounts>, String>,
    >;
    fn fetch_interaction_counts_batch_micro(
        &self,
        event_ids: Vec<EventId>,
        timeout_secs: u64,
    ) -> LocalBoxFuture<
        'static,
        Result<std::collections::HashMap<String, crate::services::interaction_counts::InteractionCounts>, String>,
    >;
    fn fetch_local_db_counts(
        &self,
        event_ids: Vec<EventId>,
    ) -> LocalBoxFuture<
        'static,
        std::collections::HashMap<String, crate::services::interaction_counts::InteractionCounts>,
    >;
    fn prime_zap_recipient_pubkeys(
        &self,
        pubkeys: Vec<PublicKey>,
    ) -> LocalBoxFuture<'static, ()>;
    fn allowed_zap_recipients(&self, event: &nostr::event::Event) -> Vec<PublicKey>;
    fn verified_zap_to(
        &self,
        receipt: &nostr::event::Event,
        target_event_id: &EventId,
        recipient_pubkey: &PublicKey,
    ) -> Option<VerifiedZapSummary>;
    fn verified_zap_for_recipients(
        &self,
        receipt: &nostr::event::Event,
        target_event_id: Option<&EventId>,
        allowed: &[PublicKey],
    ) -> Option<VerifiedZapSummary>;
    fn verified_zap_for_coordinate_recipients(
        &self,
        receipt: &nostr::event::Event,
        expected_coord: Option<&str>,
        allowed: Option<&[PublicKey]>,
    ) -> Option<(VerifiedZapSummary, String)>;
    fn verified_zap_with_comment_for_coordinate(
        &self,
        receipt: &nostr::event::Event,
        expected_coord: Option<&str>,
        allowed: Option<&[PublicKey]>,
    ) -> Option<(VerifiedZapSummary, String)>;
    fn resolve_coordinate_zap_recipients(
        &self,
        coordinate: String,
    ) -> LocalBoxFuture<'static, Vec<PublicKey>>;
    fn verified_zap_for_coordinate_map(
        &self,
        receipt: &nostr::event::Event,
        allowed_by_coord: &std::collections::HashMap<String, Vec<PublicKey>>,
    ) -> Option<(VerifiedZapSummary, String)>;
    fn search_articles(
        &self,
        query: String,
        limit: usize,
    ) -> LocalBoxFuture<'static, Result<Vec<nostr::event::Event>, String>>;
    fn fetch_user_interests(&self) -> LocalBoxFuture<'static, Vec<String>>;
    fn push_optimistic_event(&self, event: nostr::event::Event);
    fn drain_optimistic_articles(&self) -> Vec<nostr::event::Event>;
    fn load_cached_article_feed(
        &self,
        scope: ArticleFeedCacheScope,
        limit: usize,
    ) -> LocalBoxFuture<'static, Vec<nostr::event::Event>>;
    fn store_cached_article_feed(
        &self,
        scope: ArticleFeedCacheScope,
        events: Vec<nostr::event::Event>,
    ) -> LocalBoxFuture<'static, ()>;
    fn load_cached_video_feed(
        &self,
        scope: VideoFeedCacheScope,
        limit: usize,
    ) -> LocalBoxFuture<'static, Vec<nostr::event::Event>>;
    fn store_cached_video_feed(
        &self,
        scope: VideoFeedCacheScope,
        events: Vec<nostr::event::Event>,
    ) -> LocalBoxFuture<'static, ()>;
    fn invalidate_interaction_counts(&self, event_id: &str);
}

static ENGAGEMENT_PORT: LazyLock<Mutex<Option<Arc<dyn EngagementPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_engagement_port(port: Arc<dyn EngagementPort>) {
    *ENGAGEMENT_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn engagement_port() -> Option<Arc<dyn EngagementPort>> {
    ENGAGEMENT_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 13. Mostro Host Port (Wallets, Onboarding & Sidecar Prefs) ─────────

/// Signed Cashu 2-of-3 escrow bundle produced by the host Cashu wallet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MostroCashuSignedBundle {
    pub token: String,
    pub mint_url: Option<String>,
    /// Pairs of `(secret, signature)` matching `CashuProofSignature`.
    pub signatures: Vec<(String, String)>,
}

/// Expected 2-of-3 NUT-11 P2PK escrow parameters enforced at the signing boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MostroCashuEscrowSpec {
    pub buyer_pk: String,
    pub seller_pk: String,
    pub node_pk: String,
    pub canonical_mint_url: Option<String>,
    pub expected_sats: Option<u64>,
    pub min_locktime_secs: Option<u64>,
}

/// Host-implemented bridge keeping `nostrblue-mostro-ui` decoupled from
/// wallet crates (`cashu`, `spark`, `scruple`), onboarding modals, and
/// `user_prefs` sidecars.
pub trait MostroHostPort: Send + Sync {
    fn has_accepted_app_terms(&self) -> bool;
    fn load_funds_mnemonic(&self) -> Option<zeroize::Zeroizing<String>>;
    fn open_funds_key_modal(&self);
    fn funds_key_modal_open_reactive(&self) -> bool;
    fn enqueue_mostro_prefs(&self) -> LocalBoxFuture<'static, ()>;
    fn publish_mostro_prefs_now(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn publish_main_prefs_now(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn resolve_terms_acceptance(
        &self,
        cached: bool,
        blob_says_accepted: fn() -> bool,
        legacy: LocalBoxFuture<'static, Result<bool, String>>,
    ) -> LocalBoxFuture<'static, Result<bool, String>>;
    fn dispatch_trade_os_alert(&self, _title: &str, _body: &str, _now_ts: u64) {}

    // Cashu helpers
    fn cashu_mints(&self) -> Vec<String> {
        Vec::new()
    }
    fn cashu_mint_spendable_balance(&self, _mint_url: &str) -> u64 {
        0
    }
    fn cashu_create_mint_quote(
        &self,
        _mint_url: String,
        _sats: u64,
        _desc: Option<String>,
    ) -> LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async { Err("Built-in Cashu wallet is disabled in this build.".to_string()) })
    }
    fn cashu_mint_all_pending_quotes(&self) -> LocalBoxFuture<'static, (usize, u64)> {
        Box::pin(async { (0, 0) })
    }
    fn cashu_lock_2of3_escrow(
        &self,
        _mint_url: String,
        _amount_sats: u64,
        _buyer_pk: String,
        _seller_pk: String,
        _node_pk: String,
        _locktime_secs: u64,
    ) -> LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async {
            Err("Built-in Cashu wallet is disabled in this build. Paste an externally created 2-of-3 Cashu token below.".to_string())
        })
    }
    fn cashu_sign_escrow_token(
        &self,
        _token_str: &str,
        _trade_secret_hex: &str,
        _mint_url_hint: Option<String>,
        _expected_escrow: Option<&MostroCashuEscrowSpec>,
    ) -> Result<MostroCashuSignedBundle, String> {
        Err("Built-in Cashu signing is disabled in this build.".to_string())
    }
    fn cashu_sweep_escrow_token(
        &self,
        _token_str: String,
        _external_sigs: Vec<(String, String)>,
        _trade_secret_hex: String,
        _mint_url_hint: Option<String>,
        _expected_sats: Option<u64>,
    ) -> LocalBoxFuture<'static, Result<u64, String>> {
        Box::pin(async {
            Err("Built-in Cashu wallet is disabled in this build. Copy the token and signatures to sweep with an external Cashu wallet.".to_string())
        })
    }

    // Spark helpers
    fn spark_receive_state(&self) -> (Option<String>, bool) {
        (None, false)
    }
    fn spark_create_bolt11_invoice(
        &self,
        _sats: u64,
        _desc: String,
        _expiry_secs: u32,
    ) -> LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async { Err("Built-in Spark wallet is disabled in this build.".to_string()) })
    }

    // Scruple helpers
    fn scruple_is_wallet_ready(&self) -> bool {
        false
    }
    fn scruple_allocate_receive_address(&self) -> LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async { Err("Built-in Scruple wallet is disabled in this build.".to_string()) })
    }
    fn scruple_send_l1(
        &self,
        _target: String,
        _grains: u64,
        _fee_rate_override: Option<u64>,
        _fast: bool,
    ) -> LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async { Err("Built-in Scruple wallet is disabled in this build.".to_string()) })
    }
}

static MOSTRO_HOST_PORT: LazyLock<Mutex<Option<Arc<dyn MostroHostPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_mostro_host_port(port: Arc<dyn MostroHostPort>) {
    *MOSTRO_HOST_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn mostro_host_port() -> Option<Arc<dyn MostroHostPort>> {
    MOSTRO_HOST_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Shared Mostro local-storage key registry (`H1`).
///
/// Lives in `nostrblue-core` (zero `nostrblue-mostro-ui` static edges) so both
/// `mostro_split::reset_mostro_storage_lightweight` (when the lazy Mostro chunk
/// never mounted) and `nostrblue_mostro_ui::stores::mostro::reset_mostro_state`
/// sweep the exact same set of scoped and legacy storage keys without drift.
#[cfg(feature = "mostro")]
pub mod mostro_storage_keys {
    use nostrblue_platform::{secure_storage, storage};

    pub const LEGACY_NODE_CONFIG: &str = "mostro_node_config";
    pub const LEGACY_NODE_CONFIG_CLEARED: &str = "mostro_node_config_cleared";
    pub const LEGACY_RESTORE_STATE: &str = "mostro_restore_state";
    pub const LEGACY_P2P_TERMS_VERSION: &str = "p2p_terms_accepted_version";
    pub const LEGACY_TRADES: &str = "mostro_trades_v1";
    pub const LEGACY_P2P_SETTINGS: &str = "nostr_blue_p2p_settings";
    pub const LEGACY_NOTIFICATIONS: &str = "mostro_notifications_v1";
    pub const LEGACY_ADMIN_NSEC: &str = "mostro_admin_nsec";
    pub const LEGACY_CHAT_INDEX: &str = "mostro/chat_index";
    pub const LEGACY_CHAT_READ_STATE_INDEX: &str = "mostro/chat_read_state_index";
    pub const LEGACY_PUSH_TOKEN: &str = "mostro_push_token";
    pub const LEGACY_PUSH_REGISTERED_KEYS: &str = "mostro_push_registered_keys";
    pub const LEGACY_KNOWN_DAEMONS: &str = "mostro_known_daemons_v1";
    pub const LEGACY_HAS_BLOCKERS: &str = "mostro_has_blockers_v1";
    pub const LEGACY_BACKFILL_CURSOR_INDEX: &str = "mostro/backfill_cursor_index";
    pub const LEGACY_IDENTITY_EPOCH: &str = "mostro_identity_epoch";
    pub const LEGACY_INDEX_FLOOR_INDEX: &str = "mostro/index_floor_index";
    pub const LEGACY_PENDING_NEXT_TRADES: &str = "mostro_pending_next_trades_v1";
    pub const LEGACY_PENDING_DEEPLINK: &str = "mostro_pending_deeplink";

    pub fn normalize_account(account_pubkey: Option<&str>) -> Option<String> {
        account_pubkey
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
    }

    pub fn scoped_key(base: &str, account_pubkey: Option<&str>) -> String {
        match normalize_account(account_pubkey) {
            Some(pk) => format!("{base}_{pk}"),
            None => base.to_string(),
        }
    }

    pub fn node_config_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_NODE_CONFIG, account_pubkey)
    }

    pub fn node_config_cleared_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_NODE_CONFIG_CLEARED, account_pubkey)
    }

    pub fn restore_state_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_RESTORE_STATE, account_pubkey)
    }

    pub fn p2p_terms_version_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_P2P_TERMS_VERSION, account_pubkey)
    }

    pub fn has_blockers_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_HAS_BLOCKERS, account_pubkey)
    }

    pub fn backfill_cursor_index_key(account_pubkey: Option<&str>) -> String {
        match normalize_account(account_pubkey) {
            Some(pk) => format!("{LEGACY_BACKFILL_CURSOR_INDEX}/{pk}"),
            None => LEGACY_BACKFILL_CURSOR_INDEX.to_string(),
        }
    }

    pub fn identity_epoch_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_IDENTITY_EPOCH, account_pubkey)
    }

    pub fn pending_next_trades_key(account_pubkey: Option<&str>) -> String {
        scoped_key(LEGACY_PENDING_NEXT_TRADES, account_pubkey)
    }

    pub fn index_floor_index_key(account_pubkey: Option<&str>) -> String {
        match normalize_account(account_pubkey) {
            Some(pk) => format!("{LEGACY_INDEX_FLOOR_INDEX}/{pk}"),
            None => LEGACY_INDEX_FLOOR_INDEX.to_string(),
        }
    }

    pub fn index_floor_key(account_pubkey: Option<&str>, identity_pubkey_hex: &str) -> String {
        let id = identity_pubkey_hex.trim().to_ascii_lowercase();
        match normalize_account(account_pubkey) {
            Some(pk) => format!("mostro_index_floor_{pk}_{id}"),
            None => format!("mostro_index_floor_{id}"),
        }
    }

    /// Delete every persisted JSON-indexed child key stored under `index_key`,
    /// then delete `index_key` itself.
    fn delete_indexed_keys(index_key: &str) {
        if let Ok(json) = storage::get::<String>(index_key)
            && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
        {
            for k in keys {
                let _ = storage::delete(&k);
            }
        }
        let _ = storage::delete(index_key);
    }

    /// Complete synchronous sweep of all account-scoped and legacy unscoped
    /// Mostro cache keys on logout (preserving per-account `mostro_mnemonic_{pk}`,
    /// `mostro_trade_index_{pk}`, and `mostro_privacy_mode_{pk}` so offline
    /// account switches never destroy active trade seeds).
    pub fn sweep_mostro_storage_for_account(account_pubkey: Option<&str>) {
        let pk = normalize_account(account_pubkey);

        let _ = secure_storage::delete_secret(LEGACY_ADMIN_NSEC);
        let _ = storage::delete(LEGACY_ADMIN_NSEC);

        if let Some(ref pk) = pk {
            let admin_key = format!("{LEGACY_ADMIN_NSEC}_{pk}");
            let _ = secure_storage::delete_secret(&admin_key);
            let _ = storage::delete(&admin_key);

            delete_indexed_keys(&format!("{LEGACY_CHAT_INDEX}/{pk}"));
            delete_indexed_keys(&format!("{LEGACY_CHAT_READ_STATE_INDEX}/{pk}"));
            delete_indexed_keys(&format!("mostro_solver_cache_index_v1_{pk}"));
            delete_indexed_keys(&format!("{LEGACY_BACKFILL_CURSOR_INDEX}/{pk}"));

            for scoped in [
                format!("mostro_trades_v2_{pk}"),
                format!("mostro_p2p_settings_v2_{pk}"),
                format!("mostro_notifications_v2_{pk}"),
                format!("mostro_rep_attestations_v1_{pk}"),
                format!("mostro_solver_dms_v1_{pk}"),
                format!("mostro_solver_info_v1_{pk}"),
                format!("{LEGACY_NODE_CONFIG}_{pk}"),
                format!("{LEGACY_NODE_CONFIG_CLEARED}_{pk}"),
                format!("{LEGACY_RESTORE_STATE}_{pk}"),
                format!("{LEGACY_P2P_TERMS_VERSION}_{pk}"),
                format!("{LEGACY_PUSH_REGISTERED_KEYS}_{pk}"),
                format!("{LEGACY_HAS_BLOCKERS}_{pk}"),
                format!("{LEGACY_PENDING_NEXT_TRADES}_{pk}"),
            ] {
                let _ = storage::delete(&scoped);
            }
        }

        delete_indexed_keys(LEGACY_CHAT_INDEX);
        delete_indexed_keys(LEGACY_CHAT_READ_STATE_INDEX);
        delete_indexed_keys(LEGACY_BACKFILL_CURSOR_INDEX);

        for legacy in [
            LEGACY_NODE_CONFIG,
            LEGACY_NODE_CONFIG_CLEARED,
            LEGACY_RESTORE_STATE,
            LEGACY_P2P_TERMS_VERSION,
            LEGACY_TRADES,
            LEGACY_P2P_SETTINGS,
            LEGACY_NOTIFICATIONS,
            LEGACY_PUSH_TOKEN,
            LEGACY_PUSH_REGISTERED_KEYS,
            LEGACY_KNOWN_DAEMONS,
            LEGACY_HAS_BLOCKERS,
            LEGACY_PENDING_NEXT_TRADES,
            LEGACY_PENDING_DEEPLINK,
        ] {
            let _ = storage::delete(legacy);
        }
    }
}

// ─── 14. Marmot MLS Group Port (for Calendar/Events E2EE) ───────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarmotGroupSummary {
    pub mls_group_id_hex: String,
    pub name: String,
    pub member_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarmotAppEventSummary {
    pub event_id: String,
    pub sender_pubkey_hex: String,
    pub kind: u16,
    pub created_at: u64,
    pub content: String,
    pub tags: Vec<Vec<String>>,
}

pub trait MarmotGroupPort: Send + Sync {
    fn list_groups_reactive(&self) -> Vec<MarmotGroupSummary>;
    fn group_messages_tracked(&self, mls_group_id_hex: &str) -> Vec<MarmotAppEventSummary>;
    fn send_text_message(
        &self,
        mls_group_id_hex: String,
        body: String,
    ) -> LocalBoxFuture<'static, Result<String, String>>;
    fn send_app_event(
        &self,
        mls_group_id_hex: String,
        kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
    ) -> LocalBoxFuture<'static, Result<String, String>>;
}

static MARMOT_GROUP_PORT: LazyLock<Mutex<Option<Arc<dyn MarmotGroupPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_marmot_group_port(port: Arc<dyn MarmotGroupPort>) {
    *MARMOT_GROUP_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn marmot_group_port() -> Option<Arc<dyn MarmotGroupPort>> {
    MARMOT_GROUP_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 15. Calendar OS Alert Hook ─────────────────────────────────────────

pub type CalendarOsAlertHook = fn(&str, u64, &str, &str, &str);

static CALENDAR_OS_ALERT_HOOK: LazyLock<Mutex<Option<CalendarOsAlertHook>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_calendar_os_alert_hook(hook: CalendarOsAlertHook) {
    *CALENDAR_OS_ALERT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub fn dispatch_calendar_os_alert(
    dedup_key: &str,
    now_secs: u64,
    title: &str,
    body: &str,
    target_path: &str,
) {
    if let Some(hook) = *CALENDAR_OS_ALERT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
    {
        hook(dedup_key, now_secs, title, body, target_path);
    }
}

// ─── 16. Scripture Places Port (for `/maps` Scripture Layer) ──────────────

#[derive(Clone, Debug, PartialEq)]
pub struct ScripturePlaceSummary {
    pub id: String,
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub verses: Vec<u32>,
}

pub trait ScripturePlacesPort: Send + Sync {
    fn load_chapter_places(
        &self,
        book: String,
        chapter: u32,
    ) -> LocalBoxFuture<'static, Result<Vec<ScripturePlaceSummary>, String>>;
}

static SCRIPTURE_PLACES_PORT: LazyLock<Mutex<Option<Arc<dyn ScripturePlacesPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_scripture_places_port(port: Arc<dyn ScripturePlacesPort>) {
    *SCRIPTURE_PLACES_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn scripture_places_port() -> Option<Arc<dyn ScripturePlacesPort>> {
    SCRIPTURE_PLACES_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 17. Downloads Runtime Port (for Offline Map Packs) ─────────────────

pub trait DownloadsRuntimePort: Send + Sync {
    #[cfg(feature = "native")]
    fn local_url_for_rel(&self, rel: &str) -> Option<String>;
    #[cfg(feature = "native")]
    fn media_dir(&self) -> std::path::PathBuf;
    fn is_wifi_only(&self) -> bool;
}

static DOWNLOADS_RUNTIME_PORT: LazyLock<Mutex<Option<Arc<dyn DownloadsRuntimePort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_downloads_runtime_port(port: Arc<dyn DownloadsRuntimePort>) {
    *DOWNLOADS_RUNTIME_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn downloads_runtime_port() -> Option<Arc<dyn DownloadsRuntimePort>> {
    DOWNLOADS_RUNTIME_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 18. Pinboard Query Port (for Places Trip Boards Browser) ───────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinboardSummary {
    pub a_tag: String,
    pub naddr: String,
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub collaborative: bool,
    pub tags: Vec<String>,
}

pub trait PinboardQueryPort: Send + Sync {
    fn fetch_pinboards_by_domain(
        &self,
        domain: nostrblue_protocol::pinboards::BoardDomainId,
        limit: usize,
    ) -> LocalBoxFuture<'static, Result<Vec<PinboardSummary>, String>>;
}

static PINBOARD_QUERY_PORT: LazyLock<Mutex<Option<Arc<dyn PinboardQueryPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_pinboard_query_port(port: Arc<dyn PinboardQueryPort>) {
    *PINBOARD_QUERY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn pinboard_query_port() -> Option<Arc<dyn PinboardQueryPort>> {
    PINBOARD_QUERY_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 19. App-Wide Terms Accepted Hooks & Resolver ───────────────────────

pub type AppTermsAcceptedHook = fn(Option<&str>);

static APP_TERMS_ACCEPTED_HOOKS: LazyLock<Mutex<Vec<AppTermsAcceptedHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_app_terms_accepted_hook(hook: AppTermsAcceptedHook) {
    APP_TERMS_ACCEPTED_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(hook);
}

pub fn run_app_terms_accepted_hooks(pubkey_hex: Option<&str>) {
    let hooks = APP_TERMS_ACCEPTED_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for hook in hooks {
        hook(pubkey_hex);
    }
}

pub type TermsAcceptanceResolver = fn(
    bool,
    fn() -> bool,
    LocalBoxFuture<'static, Result<bool, String>>,
) -> LocalBoxFuture<'static, Result<bool, String>>;

static TERMS_ACCEPTANCE_RESOLVER: LazyLock<Mutex<Option<TermsAcceptanceResolver>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_terms_acceptance_resolver(resolver: TermsAcceptanceResolver) {
    *TERMS_ACCEPTANCE_RESOLVER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(resolver);
}

pub async fn resolve_terms_acceptance(
    local_cached: bool,
    blob_says_accepted: fn() -> bool,
    legacy_read: LocalBoxFuture<'static, Result<bool, String>>,
) -> Result<bool, String> {
    let resolver = *TERMS_ACCEPTANCE_RESOLVER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match resolver {
        Some(f) => f(local_cached, blob_says_accepted, legacy_read).await,
        None => {
            if local_cached || blob_says_accepted() {
                Ok(true)
            } else {
                legacy_read.await
            }
        }
    }
}

// ─── 20. Mostro Key Sync Port (for Onboarding & Cashu Migration) ────────

pub trait MostroKeySyncPort: Send + Sync {
    fn has_dedicated_mostro_mnemonic(&self) -> bool;
    fn stored_mnemonic(&self) -> Option<String>;
    fn restore_mnemonic(&self, words: &str) -> Result<(), String>;
    fn import_mnemonic(&self, words: &str) -> Result<(), String>;
}

static MOSTRO_KEY_SYNC_PORT: LazyLock<Mutex<Option<Arc<dyn MostroKeySyncPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_mostro_key_sync_port(port: Arc<dyn MostroKeySyncPort>) {
    *MOSTRO_KEY_SYNC_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn mostro_key_sync_port() -> Option<Arc<dyn MostroKeySyncPort>> {
    MOSTRO_KEY_SYNC_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ─── 21. Lazy Split-Chunk Lifecycle & JSON Preferences Adapters ─────────

/// Pure in-memory signal reset hooks registered lazily when a split vertical
/// chunk mounts, invoked by `account_reset::reset_account_signals()` without
/// creating static call edges from `main.wasm` into vertical crates.
static VERTICAL_SIGNAL_RESET_HOOKS: LazyLock<Mutex<Vec<SyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_vertical_signal_reset_hook(hook: SyncUnitHook) {
    push_unique(&VERTICAL_SIGNAL_RESET_HOOKS, hook);
}

pub fn run_vertical_signal_reset_hooks() {
    for hook in snapshot(&VERTICAL_SIGNAL_RESET_HOOKS) {
        hook();
    }
}

/// Callback registered once at app boot to persist/enqueue encrypted NIP-78
/// main preferences when any vertical updates a syncable preference locally.
static MAIN_PREFS_SYNC_HOOK: LazyLock<Mutex<Option<SyncUnitHook>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_main_prefs_sync_hook(hook: SyncUnitHook) {
    *MAIN_PREFS_SYNC_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub fn notify_main_prefs_changed() {
    let hook = *MAIN_PREFS_SYNC_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(cb) = hook {
        cb();
    }
}

/// Wire-compatible JSON preferences adapter registered lazily by split
/// vertical chunks so `UserPrefsBlob` can apply and snapshot vertical fields
/// without statically linking the vertical crate into `main.wasm`.
#[derive(Clone, Copy)]
pub struct VerticalPrefsAdapter {
    pub apply_json: fn(serde_json::Value),
    pub snapshot_json: fn() -> Option<serde_json::Value>,
}

static VERTICAL_PREFS_ADAPTERS: LazyLock<Mutex<std::collections::HashMap<&'static str, VerticalPrefsAdapter>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

static PENDING_VERTICAL_PREFS: LazyLock<Mutex<std::collections::HashMap<&'static str, serde_json::Value>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Register a vertical's JSON preferences adapter and immediately apply any
/// remote NIP-78 payload that arrived before the vertical chunk mounted.
pub fn register_vertical_prefs_adapter(key: &'static str, adapter: VerticalPrefsAdapter) {
    VERTICAL_PREFS_ADAPTERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, adapter);
    let pending = PENDING_VERTICAL_PREFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
    if let Some(value) = pending {
        (adapter.apply_json)(value);
    }
}

/// Apply an incoming NIP-78 JSON preference field for a vertical. If the chunk
/// has not loaded yet, retains the JSON payload (including authoritative
/// `Value::Null` deletion tombstones) so subsequent saves preserve or clear it
/// cleanly and applies it automatically upon first chunk mount.
pub fn apply_vertical_prefs_json(key: &'static str, value: serde_json::Value, retain_pending: bool) {
    let adapter = VERTICAL_PREFS_ADAPTERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .copied();
    if let Some(adapter) = adapter {
        PENDING_VERTICAL_PREFS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        (adapter.apply_json)(value);
        return;
    }
    if retain_pending {
        PENDING_VERTICAL_PREFS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, value);
    } else if !value.is_null() {
        PENDING_VERTICAL_PREFS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_insert(value);
    }
}

/// Explicitly clear any pending buffered vertical preference entry for `key`
/// when an authoritative remote NIP-78 blob deletes or omits that vertical's
/// preference field, preventing stale pending payloads from resurrecting
/// remotely deleted prefs on a subsequent save.
pub fn clear_pending_vertical_pref(key: &'static str) {
    PENDING_VERTICAL_PREFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
}

/// Inspect a buffered (unmounted) pending vertical preference entry, if any.
#[doc(hidden)]
pub fn peek_pending_vertical_pref(key: &'static str) -> Option<serde_json::Value> {
    PENDING_VERTICAL_PREFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned()
}

/// Seed a buffered pending vertical preference entry directly (test helper so
/// `UserPrefsBlob::apply` clearing tests remain isolated even after another
/// test mounts live vertical adapters in the same process).
#[doc(hidden)]
pub fn seed_pending_vertical_pref_for_test(key: &'static str, value: serde_json::Value) {
    PENDING_VERTICAL_PREFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, value);
}

/// Snapshot a vertical's syncable JSON preferences: delegates to the live
/// adapter if the chunk is loaded, otherwise preserves the last synced non-null
/// JSON payload (never re-emitting a `Value::Null` deletion tombstone).
pub fn snapshot_vertical_prefs_json(key: &'static str) -> Option<serde_json::Value> {
    let adapter = VERTICAL_PREFS_ADAPTERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .copied();
    if let Some(adapter) = adapter {
        return (adapter.snapshot_json)().filter(|v| !v.is_null());
    }
    PENDING_VERTICAL_PREFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .filter(|v| !v.is_null())
        .cloned()
}

/// Clear buffered remote vertical preferences on logout / account switch.
pub fn clear_pending_vertical_prefs() {
    PENDING_VERTICAL_PREFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Slide-over marketplace CartSheet open state. Lives in `nostrblue-core` so
/// `Layout` and `back_navigation` can observe/dismiss it without statically
/// linking `nostrblue-shop` into `main.wasm`.
pub static CART_DRAWER_OPEN: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Floating live-stream mini-player active flag. Lives in `nostrblue-core` so
/// `Layout` only lazy-loads `chunk:video_live` when a mini-player is active.
pub static LIVE_MINI_PLAYER_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);

/// Hook invoked when NIP-17 DM sync unwraps a NIP-99 commerce rumor (kind 16/17).
pub type CommerceRumorIngestor = fn(String, &nostr::nips::nip59::UnwrappedGift);

const PENDING_COMMERCE_RUMORS_CAP: usize = 256;

static COMMERCE_RUMOR_INGESTOR: LazyLock<Mutex<Option<CommerceRumorIngestor>>> =
    LazyLock::new(|| Mutex::new(None));

static PENDING_COMMERCE_RUMORS: LazyLock<Mutex<Vec<(String, nostr::nips::nip59::UnwrappedGift)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Register `nostrblue-shop`'s commerce rumor ingestor and drain any rumors
/// unwrapped before the shop split chunk mounted.
pub fn register_commerce_rumor_ingestor(hook: CommerceRumorIngestor) {
    *COMMERCE_RUMOR_INGESTOR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    let pending = std::mem::take(
        &mut *PENDING_COMMERCE_RUMORS
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    for (gift_wrap_id, unwrapped) in pending {
        hook(gift_wrap_id, &unwrapped);
    }
}

/// Route an unwrapped NIP-99 commerce rumor to `nostrblue-shop` if loaded, or
/// buffer it (bounded) until the shop chunk initializes.
pub fn ingest_commerce_rumor(gift_wrap_id: String, unwrapped: &nostr::nips::nip59::UnwrappedGift) {
    let hook = *COMMERCE_RUMOR_INGESTOR
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(f) = hook {
        f(gift_wrap_id, unwrapped);
        return;
    }
    let mut pending = PENDING_COMMERCE_RUMORS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if pending.len() >= PENDING_COMMERCE_RUMORS_CAP {
        pending.remove(0);
    }
    pending.push((gift_wrap_id, unwrapped.clone()));
}

/// Drop buffered commerce rumors on logout / account switch.
pub fn clear_pending_commerce_rumors() {
    PENDING_COMMERCE_RUMORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Whether the main NIP-78 preference slot has finished its initial load/fallback
/// pass in this session (used by lazy chunks such as `ai_chat` to decide whether
/// to run one-shot legacy d-tag migration on mount).
static MAIN_PREFS_SETTLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_main_prefs_settled(settled: bool) {
    MAIN_PREFS_SETTLED.store(settled, std::sync::atomic::Ordering::Release);
}

pub fn is_main_prefs_settled() -> bool {
    MAIN_PREFS_SETTLED.load(std::sync::atomic::Ordering::Acquire)
}

/// Async legacy-sync hooks registered by split vertical chunks (e.g. `ai_chat`
/// standalone credential migration) invoked when main prefs settle or retry.
pub type VerticalLegacySyncHook = fn() -> LocalBoxFuture<'static, ()>;

static VERTICAL_LEGACY_SYNC_HOOKS: LazyLock<Mutex<Vec<VerticalLegacySyncHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_vertical_legacy_sync_hook(hook: VerticalLegacySyncHook) {
    push_unique(&VERTICAL_LEGACY_SYNC_HOOKS, hook);
}

pub async fn run_vertical_legacy_sync_hooks() {
    for hook in snapshot(&VERTICAL_LEGACY_SYNC_HOOKS) {
        hook().await;
    }
}

/// Async calendar-reminders tick hook registered lazily by `chunk:events_places`
/// so global background watchers (`src/routes/watchers.rs`) can fire OS calendar
/// reminders across every route without statically linking `nostrblue-events-places`.
pub type CalendarRemindersTickHook = fn() -> LocalBoxFuture<'static, ()>;

static CALENDAR_REMINDERS_TICK_HOOK: LazyLock<Mutex<Option<CalendarRemindersTickHook>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_calendar_reminders_tick_hook(hook: CalendarRemindersTickHook) {
    *CALENDAR_REMINDERS_TICK_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub async fn run_calendar_reminders_tick_hook() {
    let hook = *CALENDAR_REMINDERS_TICK_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(f) = hook {
        f().await;
    }
}

/// Lightweight layout-chrome flags mirroring `nostrblue-audio`'s persistent
/// music player and zap dialog state so `Layout` can adjust bottom bar padding
/// and mount the audio player lazily without statically linking `nostrblue-audio`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioPlayerChrome {
    pub player_mounted: bool,
    pub bar_active: bool,
    pub zap_dialog_open: bool,
}

pub static AUDIO_PLAYER_CHROME: GlobalSignal<AudioPlayerChrome> =
    Signal::global(AudioPlayerChrome::default);

/// Memory trim hooks registered lazily by split vertical chunks (such as
/// `events_places` and `wallets`), invoked by root's `memory_trim` handler.
pub type VerticalTrimHook = fn(crate::stores::memory_trim::TrimLevel);

static VERTICAL_TRIM_HOOKS: LazyLock<Mutex<Vec<VerticalTrimHook>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register_vertical_trim_hook(hook: VerticalTrimHook) {
    push_unique(&VERTICAL_TRIM_HOOKS, hook);
}

pub fn run_vertical_trim_hooks(level: crate::stores::memory_trim::TrimLevel) {
    for hook in snapshot(&VERTICAL_TRIM_HOOKS) {
        hook(level);
    }
}

/// Whether the Mostro P2P vertical has been activated for this session (via
/// local Mostro state, a remote mnemonic restore, or visiting a `/mostro` route).
/// Keeps `nostrblue-mostro-ui` + `mostro-core` out of first-visit `main.wasm`.
pub static MOSTRO_ACTIVATED: GlobalSignal<bool> = Signal::global(|| false);

/// Total Mostro unread count (notifications + trade chats) mirrored by the
/// Mostro split chunk so the sidebar and notifications header stay reactive
/// without statically linking `nostrblue-mostro-ui`.
pub static MOSTRO_UNREAD_TOTAL: GlobalSignal<usize> = Signal::global(|| 0);

/// Whether Mostro currently has active trades or unclaimed bonds blocking
/// Funding Key rotation, mirrored by the Mostro split chunk.
pub static MOSTRO_HAS_BLOCKERS: GlobalSignal<bool> = Signal::global(|| false);

/// Whether the user is currently joined to a live Nests audio room (mirrors
/// `nest_room_store::NEST_ROOM.is_joined` so `Layout` and `AppWatchers` can
/// mount `NestMiniBar` / `NestSessionHost` lazily without statically linking
/// `nests` / `services::nests_audio` into `main.wasm`).
pub static NEST_ROOM_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);

/// Whether a WebRTC NIP-AC audio/video call is currently ringing, connecting,
/// or connected so `Layout` only lazy-loads `ActiveCallOverlay` inside the
/// `marmot` split chunk when a call is active (0 KB in `main.wasm` when idle).
pub static CALL_OVERLAY_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);

/// Optional dismiss-topmost-overlay hook registered by `chunk:mostro`.
pub type BoolUnitHook = fn() -> bool;

static MOSTRO_OVERLAY_DISMISS_HOOK: LazyLock<Mutex<Option<BoolUnitHook>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_mostro_overlay_dismiss_hook(hook: BoolUnitHook) {
    *MOSTRO_OVERLAY_DISMISS_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

pub fn dismiss_topmost_mostro_overlay() -> bool {
    let hook = *MOSTRO_OVERLAY_DISMISS_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    hook.is_some_and(|f| f())
}

/// Runtime lifecycle bridge registered lazily by `chunk:mostro` so `main.wasm`
/// can coordinate Mostro NIP-78 prefs, session teardown, vault unlock, and
/// terms acceptance without statically linking `nostrblue-mostro-ui` or
/// `mostro-core`.
pub trait MostroRuntimePort: Send + Sync {
    fn unregister_monitors(&self) -> LocalBoxFuture<'static, ()>;
    fn on_vault_unlock(&self);
    fn on_login_post_lists(&self, generation: u64) -> LocalBoxFuture<'static, ()>;
    fn accept_p2p_terms(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn load_and_migrate_prefs(&self) -> LocalBoxFuture<'static, ()>;
    fn start_prefs_subscription(&self) -> LocalBoxFuture<'static, ()>;
    fn stop_prefs_subscription(&self) -> LocalBoxFuture<'static, ()>;
    fn flush_prefs(&self) -> LocalBoxFuture<'static, ()>;
    fn reset_prefs_in_flight(&self);
    fn discard_prefs_pending(&self);
    fn enqueue_prefs(&self) -> LocalBoxFuture<'static, ()>;
    fn publish_prefs_now(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn legacy_load_failed(&self) -> bool;
    fn retry_failed_legacy_loads(&self) -> LocalBoxFuture<'static, ()>;
    fn clear_memory(&self);
    fn reset_state_for_account(&self, pubkey: Option<&str>);
    fn apply_p2p_terms(&self, version: u32);
    fn snapshot_p2p_terms(&self) -> Option<u32>;
}

static MOSTRO_RUNTIME_PORT: LazyLock<Mutex<Option<Arc<dyn MostroRuntimePort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_mostro_runtime_port(port: Arc<dyn MostroRuntimePort>) {
    *MOSTRO_RUNTIME_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn mostro_runtime_port() -> Option<Arc<dyn MostroRuntimePort>> {
    MOSTRO_RUNTIME_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Activate the Mostro vertical for the current session (safe to call outside a
/// Dioxus runtime in unit tests).
pub fn activate_mostro() {
    if dioxus::core::Runtime::try_current().is_some() && !*MOSTRO_ACTIVATED.peek() {
        *MOSTRO_ACTIVATED.write() = true;
    }
}

// ─── 22. Unified Messaging Projection & Marmot UI Port ──────────────────

use nostrblue_protocol::marmot_media::MarmotMediaAttachment;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, MarmotDiagnosticsSnapshot, MarmotGroupAlert,
    MarmotGroupSummary as ProtocolMarmotGroupSummary, MarmotLinkedDeviceInfo,
    MarmotOwnedKeyPackageHealth, MarmotPairingStatus, MarmotPeerPqKeyAlert,
    MarmotPendingWelcomeInfo, MarmotReinitReadiness, MarmotRelayHealthStatus,
};
use nostrblue_protocol::messaging_types::{
    ChatFeedType, ChatNotificationMode, UnifiedChatAvatar, UnifiedChatBucket, UnifiedChatId,
};

use crate::stores::entity_store::{EntityMap, GlobalEntityStore};

/// Lightweight ordered index entry for [`UNIFIED_CHAT_INDEX`].
///
/// Written only when a conversation is added, removed, re-ordered, or changes
/// bucket/pin state so per-row preview/unread updates never re-render the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnifiedChatIndexEntry {
    pub id: UnifiedChatId,
    pub bucket: UnifiedChatBucket,
    pub protocol: ChatFeedType,
    pub is_pinned: bool,
    pub last_activity_ts: u64,
}

/// Complete display projection for a single conversation row across NIP-17,
/// NIP-04, Marmot MLS, opt-in NIP-29 relay groups, and opt-in NIP-28 channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnifiedChatRow {
    pub id: UnifiedChatId,
    pub room_key: String,
    pub protocol: ChatFeedType,
    pub bucket: UnifiedChatBucket,
    pub title: String,
    pub preview: String,
    pub preview_sender_pubkey: Option<String>,
    pub avatar: UnifiedChatAvatar,
    pub last_activity_ts: u64,
    pub unread_count: u32,
    pub unread_mention_count: u32,
    pub notification_mode: ChatNotificationMode,
    pub is_pinned: bool,
    pub is_archived: bool,
    pub is_pending_invite: bool,
    pub is_post_quantum: bool,
    pub has_draft: bool,
    pub has_pending_sends: bool,
    pub target_route: RoutePath,
}

/// Single authoritative unread badge predicate shared by conversation rows,
/// `SidebarItem::Messages`, and `SidebarItem::Marmot`.
pub fn row_counts_for_badge(row: &UnifiedChatRow) -> u32 {
    if row.is_archived {
        return 0;
    }
    match row.notification_mode {
        ChatNotificationMode::Muted => 0,
        ChatNotificationMode::MentionsOnly => row.unread_mention_count,
        ChatNotificationMode::All => row
            .unread_count
            .saturating_add(u32::from(row.is_pending_invite)),
    }
}

/// Ordered conversation index for the unified `/dms` and `/marmot` inboxes.
pub static UNIFIED_CHAT_INDEX: GlobalSignal<Vec<UnifiedChatIndexEntry>> = Signal::global(Vec::new);

/// O(1) per-conversation row projection keyed by [`UnifiedChatId`].
pub static UNIFIED_CHAT_ROWS: GlobalEntityStore<UnifiedChatId, UnifiedChatRow> =
    Global::new(|| EntityMap::new(1024));

/// Outcome of accepting a pending Marmot Welcome (`W2-P1-12`).
/// Consenting to fetch an external `0xF2E1` Blossom host authorizes ONLY the
/// HTTP fetch — if the verified Welcome targets an already-active local group,
/// the host returns `RejoinOfferCreated` requiring separate user confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarmotAcceptWelcomeOutcome {
    Joined(Box<ProtocolMarmotGroupSummary>),
    RejoinOfferCreated {
        group_id_hex: String,
        welcome_id_hex: String,
    },
}

/// Outcome of declining a pending unsolicited Marmot group invitation (`W2-P1-11`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarmotDeclineInviteOutcome {
    /// Leave was published and confirmed on relays, and the group was marked declined.
    Declined,
    /// Our key holds an active admin seat alongside other live admins; require
    /// explicit confirmation before broadcasting `StepDownAndLeave`.
    AdminStepDownRequired { active_admin_count: usize },
    /// Our key is the sole live admin in `0x8003`; MLS cannot step down cleanly
    /// so the user should choose zero-contact local "Ignore & Forget".
    AdminDepletion,
}

/// Incoming Marmot Welcome awaiting user confirmation or external ratchet-tree retry.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingMarmotWelcome {
    pub wrap_event_id: String,
    pub sender_pubkey_hex: String,
    pub created_at: u64,
    pub relays: Vec<String>,
    pub group_name: String,
    pub is_post_quantum: bool,
    pub is_rejoin: bool,
    pub requires_ratchet_tree_fetch: bool,
    /// Predecessor-authenticated `encrypted-media.v2` Blossom endpoints strictly
    /// for `ReInit` Welcomes whose local predecessor group is already accepted
    /// (`!pending_confirmation`). Always empty for initial/Rejoin Welcomes (`W2-P1-12`).
    pub reinit_predecessor_blossom_endpoints: Vec<String>,
    pub info: MarmotPendingWelcomeInfo,
}

impl From<MarmotPendingWelcomeInfo> for PendingMarmotWelcome {
    fn from(info: MarmotPendingWelcomeInfo) -> Self {
        Self {
            wrap_event_id: info.welcome_id_hex.clone(),
            sender_pubkey_hex: info.welcomer_pubkey_hex.clone().unwrap_or_default(),
            created_at: info.created_at,
            relays: info.relays.clone(),
            group_name: info.group_name.clone(),
            is_post_quantum: info.is_post_quantum,
            is_rejoin: info.is_rejoin,
            requires_ratchet_tree_fetch: info.requires_ratchet_tree_fetch,
            reinit_predecessor_blossom_endpoints: Vec::new(),
            info,
        }
    }
}

/// Active MLS groups for the signed-in account.
/// Lives in `nostrblue-core` so `crates/marmot-ui` (split chunk #18) reads
/// live group state with zero static edge back into `main.wasm`.
pub static MARMOT_GROUPS: GlobalSignal<Vec<ProtocolMarmotGroupSummary>> = Signal::global(Vec::new);

/// O(1) per-group reactive store of decrypted MLS group messages keyed by
/// `mls_group_id_hex`.
pub static MARMOT_MESSAGES: GlobalEntityStore<String, Vec<DecryptedMarmotMessage>> =
    Global::new(|| EntityMap::new(256));

/// O(1) per-group reactive flag indicating whether older persisted history rows
/// exist in local encrypted storage (SQLite / IndexedDB archive chunks) beyond
/// the currently hydrated slice in [`MARMOT_MESSAGES`].
pub static MARMOT_GROUP_HAS_OLDER: GlobalEntityStore<String, bool> =
    Global::new(|| EntityMap::new(256));

/// Monotonic revision counter bumped whenever [`MARMOT_MESSAGES`] mutates so
/// the unified inbox projector can re-sync changed rows without scanning on every render.
pub static MARMOT_MESSAGES_REVISION: GlobalSignal<u64> = Signal::global(|| 0);

/// Incoming pending Welcomes waiting for confirmation or retry.
pub static MARMOT_PENDING_WELCOMES: GlobalSignal<Vec<PendingMarmotWelcome>> =
    Signal::global(Vec::new);

/// Active published KeyPackageRef hex for the current session (if published).
pub static MARMOT_KEY_PACKAGE_REF: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Currently active MLS group ID when a Marmot thread is open, so live
/// arrivals mark the room read immediately instead of firing OS notifications.
pub static ACTIVE_MLS_GROUP: GlobalSignal<Option<String>> = Signal::global(|| None);

/// True while the user is actively viewing any `/marmot/*` route.
pub static ACTIVE_MARMOT_WORKSPACE: GlobalSignal<bool> = Signal::global(|| false);

/// Reactive mirror of whether `ChatFeedType::Marmot` is opted in for the active
/// account (`DM_PREFS.enabled_chat_feeds`). Lives in `nostrblue-core` so
/// `crates/marmot-ui` (chunk #18) and `sidebar_store` read opt-in state cleanly
/// with zero static edge back into `main.wasm`.
pub static MARMOT_OPTED_IN: GlobalSignal<bool> = Signal::global(|| false);

/// Startup prerequisite and readiness snapshot for opted-in Marmot accounts.
/// Every field is strictly `pub` for Dioxus 0.8 `#[derive(Store)]` compliance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct MarmotReadinessState {
    pub checked: bool,
    pub enabled: bool,
    pub has_signer: bool,
    pub has_nip65_relays: bool,
    pub has_dm_inbox_relays: bool,
    pub has_blossom_servers: bool,
    pub vault_initialized: bool,
    pub key_packages_ready: bool,
    pub needs_setup_action: bool,
    pub missing_items: Vec<String>,
    pub last_error: Option<String>,
}

/// Global Marmot startup prerequisite & readiness store (cleared on logout).
pub static MARMOT_READINESS_STATE: GlobalStore<MarmotReadinessState> =
    Global::new(MarmotReadinessState::default);

/// Delivery state for an optimistic or queued outbound Marmot MLS message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarmotPendingSendState {
    /// Accepted into MDK's durable outbound intent queue (`SendResult::Queued`),
    /// waiting for group convergence to publish cleanly.
    AcceptedPending,
    /// Relay delivery outcome was ambiguous (`CompletionUnknown`); user may
    /// retry or wait for relay reconciliation.
    CompletionUnknown,
    /// Deterministic local or relay rejection; user may retry or discard.
    Failed,
}

/// Per-group pending or uncertain outbound MLS send tracked for UI feedback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotPendingSend {
    pub id: String,
    pub mls_group_id_hex: String,
    pub kind: u16,
    pub preview: String,
    pub state: MarmotPendingSendState,
    pub error: Option<String>,
    pub queued_intent_id_hex: Option<String>,
    pub created_at: u64,
}

/// Live status of any in-flight `marmot-pairing` SAS device-linking session.
pub static MARMOT_PAIRING_STATUS: GlobalSignal<Option<MarmotPairingStatus>> = Signal::global(|| None);

/// Unconfirmed peer `0x8011` post-quantum ML-DSA-44 identity key conflict or
/// downgrade alerts for the active account.
pub static MARMOT_PEER_PQ_ALERTS: GlobalSignal<Vec<MarmotPeerPqKeyAlert>> =
    Signal::global(Vec::new);

/// Non-blocking history sync completeness notice for a Marmot group (e.g.,
/// relay pagination hit page bounds or an intermediate MLS epoch gap was seen).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotHistoryNotice {
    pub mls_group_id_hex: String,
    pub kind: String,
    pub detail: String,
    pub created_at: u64,
}

/// Automatic `kind 1159` rejoin state for an unrecoverable Marmot group copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarmotGroupRejoinStatus {
    #[default]
    Inactive,
    Pending {
        attempts: u32,
    },
    Parked {
        attempts: u32,
    },
}

/// O(1) per-group reactive store of actionable MLS alerts (`quarantined`,
/// `unrecoverable`, `pending_commit_recovered`, `queued_intent_refused`, etc.).
pub static MARMOT_GROUP_ALERTS: GlobalEntityStore<String, Vec<MarmotGroupAlert>> =
    Global::new(|| EntityMap::new(256));

/// O(1) per-group reactive store of non-blocking history truncation / epoch gap
/// notices surfaced by Marmot sync.
pub static MARMOT_HISTORY_NOTICES: GlobalEntityStore<String, Vec<MarmotHistoryNotice>> =
    Global::new(|| EntityMap::new(256));

/// O(1) per-group reactive store of automatic `kind 1159` rejoin progress.
pub static MARMOT_REJOIN_STATUS: GlobalEntityStore<String, MarmotGroupRejoinStatus> =
    Global::new(|| EntityMap::new(256));

/// O(1) per-group reactive store of MIP-05 `marmot-push-v2` token gossip status.
pub static MARMOT_PUSH_GOSSIP_STATUS: GlobalEntityStore<
    String,
    nostrblue_protocol::marmot_types::MarmotPushGossipGroupStatus,
> = Global::new(|| EntityMap::new(256));

/// Per-group imported-history provenance & live transfer status (`kind 473`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotHistoryImportState {
    /// Active transfer device label while a Blossom overflow bundle is downloading.
    pub in_progress_label: Option<String>,
    /// Chronological provenance batches recorded for this group's timeline.
    pub batches: Vec<nostrblue_protocol::marmot_types::MarmotHistoryImportBatch>,
}

/// O(1) per-group reactive store of imported-history provenance and transfer notices.
pub static MARMOT_IMPORT_STATE: GlobalEntityStore<String, MarmotHistoryImportState> =
    Global::new(|| EntityMap::new(256));

/// Account-wide unrecognized sign-ins & high-severity compromise warnings (`P1-5`).
/// All fields are strictly `pub` for Dioxus 0.8 `#[derive(Store)]` compliance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct MarmotSignInAlertsStore {
    pub unrecognized_sign_ins: Vec<nostrblue_protocol::marmot_types::MarmotUnrecognizedSignIn>,
    pub compromise_warnings: Vec<nostrblue_protocol::marmot_types::MarmotCompromiseWarningItem>,
}

/// Reactive store of unrecognized sign-ins & compromise warnings (cleared on logout).
pub static MARMOT_SIGN_IN_ALERTS: GlobalStore<MarmotSignInAlertsStore> =
    Global::new(MarmotSignInAlertsStore::default);

/// Live per-device post-link chat enrollment & `kind 473` history transfer progress.
/// All fields are strictly `pub` for Dioxus 0.8 `#[derive(Store)]` compliance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct MarmotDeviceSyncProgress {
    pub active: bool,
    pub target_slot_hex: Option<String>,
    pub target_label: Option<String>,
    pub total_chats: usize,
    pub synced_chats: usize,
    pub history_sent_chats: usize,
    pub chats_closed_to_linked_devices: Vec<String>,
    pub leftover_chats: Vec<String>,
    pub status_message: Option<String>,
}

/// Reactive post-link device sync progress store (cleared on logout).
pub static MARMOT_DEVICE_SYNC_PROGRESS: GlobalStore<MarmotDeviceSyncProgress> =
    Global::new(MarmotDeviceSyncProgress::default);

/// Approval-sheet options captured when confirming SAS device pairing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarmotPairingApprovalOptions {
    pub peer_label: Option<String>,
    pub add_to_all_chats: bool,
    pub bring_history: bool,
}

impl Default for MarmotPairingApprovalOptions {
    fn default() -> Self {
        Self {
            peer_label: None,
            add_to_all_chats: true,
            bring_history: true,
        }
    }
}

/// O(1) per-group reactive store of queued (`AcceptedPending`) or ambiguous
/// (`CompletionUnknown`) outbound MLS sends.
pub static MARMOT_PENDING_SENDS: GlobalEntityStore<String, Vec<MarmotPendingSend>> =
    Global::new(|| EntityMap::new(256));

/// Structured availability verdict for a peer's published Marmot KeyPackages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerKpAvailability {
    #[default]
    Ready,
    NotFound,
    ObsoleteOnly,
    Incompatible,
    LookupIncomplete,
}

/// Summary of a peer's published Marmot KeyPackages (`kind 30443` / fallback `443`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarmotPeerKpStatus {
    pub pubkey_hex: String,
    pub valid_count: usize,
    pub has_post_quantum: bool,
    pub has_classical: bool,
    pub device_count: usize,
    pub all_devices_pq: bool,
    pub availability: PeerKpAvailability,
}

/// Decrypted `0x8002` Marmot group avatar payload returned by `MarmotUiPort`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecryptedGroupAvatar {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

/// Cross-vertical port implemented by root `src/lifecycle_wiring.rs` so
/// `crates/marmot-ui` (split chunk #18) invokes `marmot_store` and `dms` prefs
/// without statically linking root stores into `nostrblue-marmot-ui`.
pub trait MarmotUiPort: Send + Sync {
    // Engine, opt-in & KeyPackages
    fn enable_marmot_and_setup(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn finish_marmot_setup(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn ensure_initialized(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn publish_own_key_package(&self) -> LocalBoxFuture<'static, Result<String, String>>;
    fn rotate_key_package(&self) -> LocalBoxFuture<'static, Result<String, String>>;
    fn sync_welcomes_and_messages(&self) -> LocalBoxFuture<'static, Result<usize, String>>;
    fn fetch_peer_kp_status(
        &self,
        pubkey_hex: String,
    ) -> LocalBoxFuture<'static, Result<MarmotPeerKpStatus, String>>;

    // Group creation, invites & lifecycle
    fn create_group(
        &self,
        name: String,
        description: String,
        member_pubkeys: Vec<String>,
        relays: Vec<String>,
        disappearing_secs: Option<u64>,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn accept_welcome(
        &self,
        wrap_event_id: String,
        allow_untrusted_hosts: bool,
    ) -> LocalBoxFuture<'static, Result<MarmotAcceptWelcomeOutcome, String>>;
    fn dismiss_welcome(&self, wrap_event_id: String) -> LocalBoxFuture<'static, Result<(), String>>;
    fn accept_pending_group_invitation(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn decline_pending_group_invitation(
        &self,
        group_id: String,
        confirm_admin_step_down: bool,
    ) -> LocalBoxFuture<'static, Result<MarmotDeclineInviteOutcome, String>>;
    fn decline_pending_group_invitation_local(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn add_members(
        &self,
        group_id: String,
        member_pubkeys: Vec<String>,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn remove_member(
        &self,
        group_id: String,
        member_pubkey: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn update_group_metadata(
        &self,
        group_id: String,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn update_group_blossom_endpoints(
        &self,
        group_id: String,
        endpoints: Vec<String>,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn set_admin_pubkeys(
        &self,
        group_id: String,
        admin_pubkeys: Vec<String>,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn set_disappearing_timer(
        &self,
        group_id: String,
        retention_secs: u64,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn rotate_group_keys(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn upgrade_group_capabilities(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn get_reinit_readiness(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<MarmotReinitReadiness, String>>;
    fn request_reinit_key_packages(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn upgrade_group_to_post_quantum(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<String, String>>;
    fn sync_own_devices_into_chat(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn retry_group_hydration(&self, group_id: String) -> LocalBoxFuture<'static, Result<(), String>>;
    fn retry_group_rejoin(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<MarmotGroupRejoinStatus, String>>;
    fn dismiss_group_alert(&self, group_id: &str, index: usize);
    fn dismiss_history_notice(&self, group_id: &str);
    fn retry_pending_send(
        &self,
        group_id: String,
        send_id: String,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn discard_pending_send(&self, group_id: &str, send_id: &str);
    fn leave_group(&self, group_id: String) -> LocalBoxFuture<'static, Result<(), String>>;
    fn disband_group(&self, group_id: String) -> LocalBoxFuture<'static, Result<(), String>>;
    fn delete_solo_group(&self, group_id: String) -> LocalBoxFuture<'static, Result<(), String>>;

    // Messaging & rich inner kinds
    fn send_group_message(
        &self,
        group_id: String,
        content: String,
        reply_to: Option<String>,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn send_group_rumor(
        &self,
        group_id: String,
        kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn send_group_reaction(
        &self,
        group_id: String,
        target_id: String,
        emoji: String,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn send_group_custom_reaction(
        &self,
        group_id: String,
        target_id: String,
        shortcode: String,
        emoji_url: String,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn send_group_message_edit(
        &self,
        group_id: String,
        target_id: String,
        new_content: String,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn send_group_message_delete(
        &self,
        group_id: String,
        target_id: String,
        reason: Option<String>,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn delete_group_message_local(
        &self,
        group_id: String,
        target_id: String,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn load_older_group_messages(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<usize, String>>;

    // Encrypted media & avatars
    fn send_group_media(
        &self,
        group_id: String,
        bytes: Vec<u8>,
        mime_type: String,
        filename: String,
        caption: String,
        reply_to: Option<String>,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn send_group_media_batch(
        &self,
        group_id: String,
        items: Vec<(Vec<u8>, String, String)>,
        caption: String,
        reply_to: Option<String>,
    ) -> LocalBoxFuture<'static, Result<DecryptedMarmotMessage, String>>;
    fn fetch_and_decrypt_group_media(
        &self,
        group_id: String,
        attachment: MarmotMediaAttachment,
    ) -> LocalBoxFuture<'static, Result<Vec<u8>, String>>;
    fn upload_and_set_group_avatar(
        &self,
        group_id: String,
        bytes: Vec<u8>,
        mime_type: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn clear_group_avatar(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<ProtocolMarmotGroupSummary, String>>;
    fn fetch_and_decrypt_group_avatar(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<Option<DecryptedGroupAvatar>, String>>;

    // Diagnostics, operational visibility, PQ key pinning & device pairing
    fn get_group_diagnostics(
        &self,
        group_id: String,
    ) -> LocalBoxFuture<'static, Result<MarmotDiagnosticsSnapshot, String>>;
    fn check_own_key_package_health(
        &self,
    ) -> LocalBoxFuture<'static, Result<MarmotOwnedKeyPackageHealth, String>>;
    fn list_linked_devices(
        &self,
    ) -> LocalBoxFuture<'static, Result<Vec<MarmotLinkedDeviceInfo>, String>>;
    #[allow(clippy::too_many_arguments)]
    fn update_linked_device_entry(
        &self,
        device_group_id: String,
        slot_id: String,
        label: String,
        add_to_all_chats: bool,
        bring_history: bool,
        keep_while_inactive: bool,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn unlink_device(
        &self,
        device_group_id: String,
        slot_id: String,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn list_peer_pq_key_alerts(
        &self,
    ) -> LocalBoxFuture<'static, Result<Vec<MarmotPeerPqKeyAlert>, String>>;
    fn confirm_peer_pq_key(
        &self,
        account_id_hex: String,
        observed_pq_key_hash_hex: Option<String>,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn dismiss_peer_pq_key_alert(
        &self,
        account_id_hex: String,
        observed_pq_key_hash_hex: Option<String>,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
    fn group_relay_health(&self, relays: &[String]) -> Vec<MarmotRelayHealthStatus>;
    fn pairing_start_new_device(
        &self,
    ) -> LocalBoxFuture<'static, Result<Option<MarmotPairingStatus>, String>>;
    fn pairing_answer_existing_device(
        &self,
    ) -> LocalBoxFuture<'static, Result<Option<MarmotPairingStatus>, String>>;
    fn pairing_confirm_sas(
        &self,
        device_group_id_hex: Option<String>,
    ) -> LocalBoxFuture<'static, Result<Option<MarmotPairingStatus>, String>>;
    fn pairing_confirm_sas_with_options(
        &self,
        device_group_id_hex: Option<String>,
        options: MarmotPairingApprovalOptions,
    ) -> LocalBoxFuture<'static, Result<Option<MarmotPairingStatus>, String>>;
    fn pairing_report_sas_mismatch(
        &self,
    ) -> LocalBoxFuture<'static, Result<Option<MarmotPairingStatus>, String>>;
    fn pairing_cancel(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn check_sign_in_alerts(
        &self,
    ) -> LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotSignInAlertsSnapshot, String>,
    >;
    fn respond_to_unrecognized_sign_in(
        &self,
        slot_id_hex: String,
        action: String,
    ) -> LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotSignInAlertsSnapshot, String>,
    >;
    fn dismiss_compromise_warning(&self) -> LocalBoxFuture<'static, Result<(), String>>;
    fn get_device_security_summary(
        &self,
    ) -> LocalBoxFuture<
        'static,
        Result<nostrblue_protocol::marmot_types::MarmotDeviceSecuritySummary, String>,
    >;
    fn reset_device_group_for_repair(&self) -> LocalBoxFuture<'static, Result<(), String>>;

    // Per-room read state, drafts & preferences
    fn mark_group_read(&self, group_id: &str);
    fn mark_all_groups_read(&self);
    fn group_unread_count(&self, group_id: &str) -> u32;
    fn group_last_read_ts(&self, group_id: &str) -> u64;
    fn room_notification_mode(&self, room_key: &str) -> ChatNotificationMode;
    fn set_room_notification_mode(&self, room_key: &str, mode: ChatNotificationMode);
    fn is_room_pinned(&self, room_key: &str) -> bool;
    fn toggle_pin_room(&self, room_key: &str);
    fn is_room_archived(&self, room_key: &str) -> bool;
    fn toggle_archive_room(&self, room_key: &str);
    fn get_draft_peek(&self, room_key: &str) -> String;
    fn set_draft(&self, room_key: &str, text: String);
    fn default_disappearing_secs(&self) -> u64;
    fn link_previews_enabled(&self) -> bool;
    fn auto_decrypt_known_media(&self) -> bool;
}

static MARMOT_UI_PORT: LazyLock<Mutex<Option<Arc<dyn MarmotUiPort>>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn register_marmot_ui_port(port: Arc<dyn MarmotUiPort>) {
    *MARMOT_UI_PORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(port);
}

pub fn marmot_ui_port() -> Option<Arc<dyn MarmotUiPort>> {
    MARMOT_UI_PORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(test)]
mod messaging_badge_tests {
    use super::*;

    fn sample_row() -> UnifiedChatRow {
        UnifiedChatRow {
            id: UnifiedChatId::Marmot("abcd".to_string()),
            room_key: "mls:abcd".to_string(),
            protocol: ChatFeedType::Marmot,
            bucket: UnifiedChatBucket::Known,
            title: "Test".to_string(),
            preview: "Hello".to_string(),
            preview_sender_pubkey: None,
            avatar: UnifiedChatAvatar::SingleUser("11".repeat(32)),
            last_activity_ts: 100,
            unread_count: 3,
            unread_mention_count: 1,
            notification_mode: ChatNotificationMode::All,
            is_pinned: false,
            is_archived: false,
            is_pending_invite: false,
            is_post_quantum: true,
            has_draft: false,
            has_pending_sends: false,
            target_route: RoutePath::new("/marmot/abcd"),
        }
    }

    #[test]
    fn row_counts_for_badge_respects_mode_archive_and_invites() {
        let mut row = sample_row();
        assert_eq!(row_counts_for_badge(&row), 3);

        row.is_pending_invite = true;
        assert_eq!(row_counts_for_badge(&row), 4);

        row.notification_mode = ChatNotificationMode::MentionsOnly;
        assert_eq!(row_counts_for_badge(&row), 1);

        row.notification_mode = ChatNotificationMode::Muted;
        assert_eq!(row_counts_for_badge(&row), 0);

        row.notification_mode = ChatNotificationMode::All;
        row.is_archived = true;
        assert_eq!(row_counts_for_badge(&row), 0);
    }

    #[test]
    fn pending_vertical_prefs_clear_and_null_tombstone_prevent_resurrection() {
        const KEY_WEATHER: &str = "test_p2_53_weather";
        const KEY_SHOPPER: &str = "test_p2_53_shopper";
        clear_pending_vertical_pref(KEY_WEATHER);
        clear_pending_vertical_pref(KEY_SHOPPER);

        // Cache seeds a pending entry before remote blob arrives.
        apply_vertical_prefs_json(KEY_WEATHER, serde_json::json!({"unit": "F"}), false);
        assert_eq!(
            snapshot_vertical_prefs_json(KEY_WEATHER),
            Some(serde_json::json!({"unit": "F"}))
        );

        // Authoritative remote deletion clears the pending entry so save never resurrects it.
        clear_pending_vertical_pref(KEY_WEATHER);
        assert_eq!(snapshot_vertical_prefs_json(KEY_WEATHER), None);

        // Authoritative Value::Null tombstone (e.g. shopper_presets) overwrites prior pending
        // value, snapshots as None (never Some(Null)), and blocks stale cache resurrection.
        apply_vertical_prefs_json(KEY_SHOPPER, serde_json::json!({"email": "a@b.c"}), true);
        assert!(snapshot_vertical_prefs_json(KEY_SHOPPER).is_some());
        apply_vertical_prefs_json(KEY_SHOPPER, serde_json::Value::Null, true);
        assert_eq!(snapshot_vertical_prefs_json(KEY_SHOPPER), None);
        apply_vertical_prefs_json(KEY_SHOPPER, serde_json::json!({"email": "stale"}), false);
        assert_eq!(
            snapshot_vertical_prefs_json(KEY_SHOPPER),
            None,
            "stale cache must not resurrect a remotely cleared Value::Null vertical pref"
        );

        clear_pending_vertical_pref(KEY_WEATHER);
        clear_pending_vertical_pref(KEY_SHOPPER);
    }

    #[cfg(all(feature = "mostro", feature = "native"))]
    #[test]
    fn sweep_mostro_storage_clears_pending_deeplink() {
        let _ = nostrblue_platform::storage::set(
            mostro_storage_keys::LEGACY_PENDING_DEEPLINK,
            &"mostro:order-123".to_string(),
        );
        assert_eq!(
            nostrblue_platform::storage::get::<String>(mostro_storage_keys::LEGACY_PENDING_DEEPLINK)
                .ok()
                .as_deref(),
            Some("mostro:order-123")
        );

        mostro_storage_keys::sweep_mostro_storage_for_account(Some(&"aa".repeat(32)));

        assert!(
            nostrblue_platform::storage::get::<String>(mostro_storage_keys::LEGACY_PENDING_DEEPLINK)
                .is_err(),
            "logout storage sweep must clear mostro_pending_deeplink"
        );
    }
}
