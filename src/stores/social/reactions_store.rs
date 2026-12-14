use crate::platform::storage;
use crate::stores::sidebar_store::Nip78LoadState;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::{auth_store, nostr_client};
/// NIP-78: Preferred Reactions Storage
/// Stores user's preferred reaction emojis on Nostr relays using kind 30078 events
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, FromBech32, Kind};

use serde::{Deserialize, Serialize};
use std::time::Duration;
/// Represents an emoji for reactions (standard or custom per NIP-30).
#[derive(Clone, Debug, PartialEq)]
pub enum ReactionEmoji {
    /// Standard unicode emoji (e.g., "❤️", "👍")
    Standard(String),
    /// Custom emoji with shortcode and URL (NIP-30)
    Custom { shortcode: String, url: String },
    /// Simple like (+)
    Like,
    /// Unlike (-)
    Unlike,
}
impl ReactionEmoji {
    /// Get the content string for the reaction event
    pub fn content(&self) -> String {
        match self {
            Self::Standard(emoji) => emoji.clone(),
            Self::Custom { shortcode, .. } => format!(":{}:", shortcode),
            Self::Like => "+".to_string(),
            Self::Unlike => "-".to_string(),
        }
    }
    /// Get emoji tag data if this is a custom emoji (shortcode, url)
    pub fn emoji_tag(&self) -> Option<(String, String)> {
        match self {
            Self::Custom { shortcode, url } => Some((shortcode.clone(), url.clone())),
            _ => None,
        }
    }
}
/// A user's preferred reaction - either a standard unicode emoji or a custom NIP-30 emoji
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PreferredReaction {
    #[serde(rename = "standard")]
    Standard { emoji: String },
    #[serde(rename = "custom")]
    Custom { shortcode: String, url: String },
}
impl PreferredReaction {
    /// Convert to ReactionEmoji for use with the reaction hook
    pub fn to_reaction_emoji(&self) -> ReactionEmoji {
        match self {
            Self::Standard { emoji } => ReactionEmoji::Standard(emoji.clone()),
            Self::Custom { shortcode, url } => ReactionEmoji::Custom {
                shortcode: shortcode.clone(),
                url: url.clone(),
            },
        }
    }
    /// Render the emoji content (for display)
    pub fn display(&self) -> String {
        match self {
            Self::Standard { emoji } => emoji.clone(),
            Self::Custom { shortcode, .. } => format!(":{}:", shortcode),
        }
    }
}
/// NIP-78 data structure for storing reactions
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReactionsData {
    reactions: Vec<PreferredReaction>,
    #[serde(default)]
    version: u32,
}
impl Default for ReactionsData {
    fn default() -> Self {
        Self {
            reactions: default_reactions(),
            version: 1,
        }
    }
}
/// NIP-78 kind for arbitrary custom app data
const APP_DATA_KIND: u16 = 30078;
/// D tag identifier for reaction preferences
const REACTIONS_D_TAG: &str = "nostr.blue/reactions";
/// localStorage key for caching reaction preferences
const REACTIONS_LOCAL_STORAGE_KEY: &str = "nostr_blue_reaction_prefs";
/// Maximum number of preferred reactions
pub const MAX_REACTIONS: usize = 10;
/// Default emoji reactions (used when user has no custom preferences)
const DEFAULT_EMOJIS: &[&str] = &["❤️", "👍", "😂", "🔥", "😮", "😢", "🎉", "🤔", "👀", "🙏"];
/// Create the default reactions list
pub fn default_reactions() -> Vec<PreferredReaction> {
    DEFAULT_EMOJIS
        .iter()
        .map(|e| PreferredReaction::Standard {
            emoji: e.to_string(),
        })
        .collect()
}
/// Global state for preferred reactions
pub static PREFERRED_REACTIONS: GlobalSignal<Vec<PreferredReaction>> =
    Signal::global(default_reactions);
/// NIP-78 load state for reaction preferences
pub static REACTIONS_STATE: GlobalSignal<Nip78LoadState> = Signal::global(Nip78LoadState::default);
/// Get the user's default reaction (first in the list)
pub fn get_default_reaction() -> Option<PreferredReaction> {
    PREFERRED_REACTIONS.read().first().cloned()
}
/// localStorage key scoped per account (falls back to legacy unscoped key on read)
fn reactions_storage_key(pubkey: Option<&str>) -> String {
    match pubkey {
        Some(pk) if !pk.is_empty() => format!("{REACTIONS_LOCAL_STORAGE_KEY}:{pk}"),
        _ => REACTIONS_LOCAL_STORAGE_KEY.to_string(),
    }
}

/// Load cached reaction preferences from localStorage (pubkey-scoped with legacy fallback)
fn load_cached_reactions(pubkey: Option<&str>) -> Option<ReactionsData> {
    if let Some(pk) = pubkey.filter(|s| !s.is_empty()) {
        let scoped_key = reactions_storage_key(Some(pk));
        if let Some(data) = storage::get::<String>(&scoped_key)
            .ok()
            .and_then(|json| serde_json::from_str::<ReactionsData>(&json).ok())
        {
            return Some(data);
        }
    }
    storage::get::<String>(REACTIONS_LOCAL_STORAGE_KEY)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
}

/// Save reaction preferences to localStorage (pubkey-scoped when logged in)
fn cache_reactions(pubkey: Option<&str>, data: &ReactionsData) {
    let key = reactions_storage_key(pubkey);
    if let Ok(json) = serde_json::to_string(data) {
        let _ = storage::set(&key, &json);
    }
}

/// Initialize reactions from localStorage cache (synchronous, for instant UI)
/// Call this during app init BEFORE async client initialization
pub fn init_reactions_from_cache() {
    let pk = auth_store::AUTH_STATE.peek().pubkey.clone();
    if let Some(cached) = load_cached_reactions(pk.as_deref()) {
        if !cached.reactions.is_empty() {
            log::info!(
                "Initialized {} reactions from localStorage",
                cached.reactions.len()
            );
            let reactions: Vec<PreferredReaction> =
                cached.reactions.into_iter().take(MAX_REACTIONS).collect();
            *PREFERRED_REACTIONS.write() = reactions;
        }
    }
}
/// Load preferred reactions from Nostr relays (NIP-78)
/// Uses a 3-step loading strategy for reliability:
/// 1. Load from localStorage first for instant UI
/// 2. Query local database (nostr-sdk caches events)
/// 3. Fetch from relays to sync any updates
pub async fn load_preferred_reactions() {
    {
        let state = REACTIONS_STATE.read().clone();
        if state.is_loading() {
            return;
        }
        *REACTIONS_STATE.write() = Nip78LoadState::Loading;
    }
    let generation = auth_store::session_generation();
    let pubkey_str = auth_store::AUTH_STATE.read().pubkey.clone();
    log::info!("Loading preferred reactions...");
    let mut loaded_from_cache = false;
    let unified_ts = *crate::stores::user_prefs::USER_PREFS_CREATED_AT.peek();
    if unified_ts.is_none() {
        if let Some(cached) = load_cached_reactions(pubkey_str.as_deref()) {
            if !cached.reactions.is_empty() {
                log::info!(
                    "Loaded {} reactions from localStorage",
                    cached.reactions.len()
                );
                let reactions: Vec<PreferredReaction> =
                    cached.reactions.into_iter().take(MAX_REACTIONS).collect();
                *PREFERRED_REACTIONS.write() = reactions;
                loaded_from_cache = true;
            }
        }
    }
    if !auth_store::is_authenticated() {
        log::info!(
            "Not authenticated, using {} reactions",
            if loaded_from_cache {
                "cached"
            } else {
                "default"
            }
        );
        *REACTIONS_STATE.write() = Nip78LoadState::LoadedDefaults;
        return;
    }
    let client = match nostr_client::NOSTR_CLIENT.read().as_ref() {
        Some(c) => c.clone(),
        None => {
            log::warn!("Client not initialized");
            *REACTIONS_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else {
                Nip78LoadState::Failed("Client not initialized".into())
            };
            return;
        }
    };
    let pubkey = match pubkey_str.as_ref() {
        Some(pk_str) => {
            match nostr::key::PublicKey::from_bech32(pk_str)
                .or_else(|_| nostr::key::PublicKey::from_hex(pk_str))
            {
                Ok(pk) => pk,
                Err(e) => {
                    log::error!("Invalid pubkey: {}", e);
                    *REACTIONS_STATE.write() = if loaded_from_cache {
                        Nip78LoadState::Loaded
                    } else {
                        Nip78LoadState::Failed(format!("Invalid pubkey: {}", e))
                    };
                    return;
                }
            }
        }
        None => {
            log::warn!("No pubkey available");
            *REACTIONS_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else {
                Nip78LoadState::Failed("No pubkey available".into())
            };
            return;
        }
    };
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(APP_DATA_KIND))
        .identifier(REACTIONS_D_TAG)
        .limit(1);
    if let Ok(db_events) = client.database().query(filter.clone()).await {
        if !auth_store::session_current(generation) {
            return;
        }
        let unified_ts = *crate::stores::user_prefs::USER_PREFS_CREATED_AT.peek();
        if let Some(event) = db_events.into_iter().max_by_key(|event| event.created_at) {
            if unified_ts.is_none_or(|uts| event.created_at.as_secs() > uts) {
                log::info!("Found reactions preference in local database: {}", event.id);
                if let Ok(data) = serde_json::from_str::<ReactionsData>(&event.content) {
                    if !data.reactions.is_empty() {
                        let reactions: Vec<PreferredReaction> = data
                            .reactions
                            .clone()
                            .into_iter()
                            .take(MAX_REACTIONS)
                            .collect();
                        *PREFERRED_REACTIONS.write() = reactions;
                        cache_reactions(pubkey_str.as_deref(), &data);
                        loaded_from_cache = true;
                    }
                }
            }
        }
    }
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "reactions_store::load_preferred_reactions",
    )
    .await;
    if !auth_store::session_current(generation) {
        return;
    }
    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session must not apply the previous
    // account's data under the next one.
    if !auth_store::session_current(generation) {
        log::info!("Reactions load: session changed during fetch, not applying");
        return;
    }
    let unified_ts = *crate::stores::user_prefs::USER_PREFS_CREATED_AT.peek();
    match fetched {
        Ok(Some(event)) => {
            if unified_ts.is_some_and(|uts| event.created_at.as_secs() <= uts) {
                log::info!(
                    "Ignoring legacy reactions event {} older than unified prefs ({})",
                    event.id,
                    unified_ts.unwrap_or_default()
                );
                *REACTIONS_STATE.write() = Nip78LoadState::Loaded;
                return;
            }
            log::info!("Found reactions preference event from relays: {}", event.id);
            match serde_json::from_str::<ReactionsData>(&event.content) {
                Ok(data) => {
                    if !data.reactions.is_empty() {
                        let reactions: Vec<PreferredReaction> = data
                            .reactions
                            .clone()
                            .into_iter()
                            .take(MAX_REACTIONS)
                            .collect();
                        log::info!(
                            "Loaded {} preferred reactions from Nostr relays",
                            reactions.len()
                        );
                        *PREFERRED_REACTIONS.write() = reactions;
                        cache_reactions(pubkey_str.as_deref(), &data);
                    }
                    *REACTIONS_STATE.write() = Nip78LoadState::Loaded;
                }
                Err(e) => {
                    log::warn!("Failed to parse reactions data: {}", e);
                    *REACTIONS_STATE.write() = if loaded_from_cache {
                        Nip78LoadState::Loaded
                    } else {
                        Nip78LoadState::Failed(format!("Parse error: {}", e))
                    };
                }
            }
        }
        Ok(None) => {
            log::info!("No reactions preferences found on relays");
            *REACTIONS_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else if !*USER_RELAYS_APPLIED.peek() {
                Nip78LoadState::Failed(
                    "User relays not applied, retry needed".into(),
                )
            } else {
                Nip78LoadState::LoadedDefaults
            };
        }
        Err(e) => {
            log::warn!("Failed to fetch reactions preferences: {}", e);
            *REACTIONS_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else {
                Nip78LoadState::Failed(e.to_string())
            };
        }
    }
}
/// Save preferred reactions to Nostr relays (NIP-78)
pub async fn save_preferred_reactions(reactions: Vec<PreferredReaction>) -> Result<(), String> {
    log::info!(
        "Saving {} preferred reactions to Nostr (NIP-78)...",
        reactions.len()
    );
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    if reactions.len() > MAX_REACTIONS {
        return Err(format!("Too many reactions (max {})", MAX_REACTIONS));
    }
    let generation = auth_store::session_generation();
    let pubkey_str = auth_store::AUTH_STATE.read().pubkey.clone();
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(generation) {
        return Err("Session changed while saving reactions".to_string());
    }
    let data = ReactionsData {
        reactions: reactions.clone(),
        version: 1,
    };
    log::info!("Reactions preferences saved via encrypted NIP-78 preferences");
    cache_reactions(pubkey_str.as_deref(), &data);
    *PREFERRED_REACTIONS.write() = reactions;
    // Publish strictly via the encrypted unified NIP-78 blob (no plaintext dual-publish).
    crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    if auth_store::session_current(generation) {
        *REACTIONS_STATE.write() = Nip78LoadState::Loaded;
    }
    Ok(())
}
