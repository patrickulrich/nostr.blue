//! NIP-65: Relay List Metadata (kind 10002)
//! NIP-17: Private Direct Message Relay Lists (kind 10050)
//!
//! This module provides centralized relay management using Nostr-native relay lists.
//! It implements the Outbox model for intelligent relay routing.

use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

mod apply;
mod indexers;
mod parse;
mod publish;

pub use apply::*;
pub use indexers::*;
pub use parse::*;
pub use publish::*;

/// Configuration for a single relay with read/write permissions
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RelayConfig {
    pub url: String,
    pub read: bool,
    pub write: bool,
}
/// Complete relay metadata for a user (both kind 10002 and 10050)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RelayListMetadata {
    pub relays: Vec<RelayConfig>,
    pub dm_relays: Vec<String>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub dm_relays_updated_at: u64,
}
/// Current user's relay metadata
pub static USER_RELAY_METADATA: GlobalSignal<Option<RelayListMetadata>> = Signal::global(|| None);
/// Default NIP-65 relay URLs
pub const DEFAULT_NIP65_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
];
/// Default DM inbox relay URLs (NIP-17 — AUTH-enforcing relays)
pub const DEFAULT_DM_RELAYS: &[&str] = &[
    "wss://auth.nostr1.com",
    "wss://relay.0xchat.com",
    "wss://nip17.com",
];
/// Default relays to use when no kind 10002 is found
pub fn default_relays() -> Vec<RelayConfig> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![RelayConfig {
            url: e2e_url,
            read: true,
            write: true,
        }];
    }
    DEFAULT_NIP65_RELAYS
        .iter()
        .map(|url| RelayConfig {
            url: url.to_string(),
            read: true,
            write: true,
        })
        .collect()
}
/// Default DM relays to use when no kind 10050 is found
pub fn default_dm_relays() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    DEFAULT_DM_RELAYS.iter().map(|s| s.to_string()).collect()
}
/// Search relays (NIP-51 kind 10007)
pub static SEARCH_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Blocked relays (NIP-51 kind 10006)
pub static BLOCKED_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Local relays (stored in browser, not published to Nostr)
pub static LOCAL_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Broadcast relays (stored locally, used for manual re-broadcasting only)
pub static BROADCAST_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Indexer relays (NIP-51 private list, kind 10086 — community convention) for
/// discovering user metadata. Private-by-default on publish; read merges
/// public tags with the NIP-44-encrypted `.content`.
pub static INDEXER_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Proxy relays (NIP-51 private list, kind 10087 — community convention) for
/// fallback when users lack NIP-65
pub static PROXY_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Trusted relays (NIP-51 private list, kind 10089 — community convention) for
/// sensitive operations
pub static TRUSTED_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Private outbox relays (kind 10013) for personal storage
pub static OUTBOX_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Favorite/feed relays (kind 10012) for feed aggregation
pub static FAVORITE_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
pub const DEFAULT_INDEXER_RELAYS: &[&str] = &[
    "wss://indexer.coracle.social",
    "wss://directory.yabu.me",
    "wss://profiles.nostr1.com",
    "wss://relay.nos.social",
    "wss://relay.primal.net",
];
pub const DEFAULT_FAVORITE_RELAYS: &[&str] = &[
    "wss://nostr.wine",
    "wss://news.utxo.one",
];
pub fn default_indexer_relays() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    DEFAULT_INDEXER_RELAYS.iter().map(|s| s.to_string()).collect()
}
pub fn default_favorite_relays() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    DEFAULT_FAVORITE_RELAYS.iter().map(|s| s.to_string()).collect()
}
pub fn get_indexer_relay_urls() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    let relays = INDEXER_RELAYS.peek().clone();
    if relays.is_empty() {
        default_indexer_relays()
    } else {
        relays
    }
}
/// Default search relay URLs (NIP-50 compatible) for new accounts and
/// logged-out sessions. Existing users with a published kind-10007 search
/// relay list strictly keep their own configured list.
pub const DEFAULT_SEARCH_RELAYS: &[&str] = &[
    "wss://search.brainstorm.world",
    "wss://relay.ditto.pub",
    "wss://nostr.wine",
];

/// Previous hardcoded default search relays, used strictly to detect old
/// uncustomized disk mirrors when upgrading users who never published a
/// kind-10007 search relay list.
pub const LEGACY_DEFAULT_SEARCH_RELAYS: &[&str] = &[
    "wss://relay.nostr.band",
    "wss://search.nos.today",
    "wss://nostr.wine",
    "wss://relay.noswhere.com",
    "wss://relay.ditto.pub",
];

/// Whether `SEARCH_RELAYS` currently reflects an explicit user-configured list
/// (published kind-10007 event or saved Settings choice) rather than fallback
/// defaults. Reset on logout in `account_reset.rs`.
static SEARCH_RELAYS_IS_USER_LIST: AtomicBool = AtomicBool::new(false);

pub fn is_search_relays_user_configured() -> bool {
    SEARCH_RELAYS_IS_USER_LIST.load(Ordering::SeqCst)
}

pub fn set_search_relays_user_configured(is_user_list: bool) {
    SEARCH_RELAYS_IS_USER_LIST.store(is_user_list, Ordering::SeqCst);
}

/// Whether `FAVORITE_RELAYS` currently reflects an explicit user-configured list
/// (published kind-10012 event or saved Settings choice) rather than fallback
/// defaults. Reset on logout in `account_reset.rs`.
static FAVORITE_RELAYS_IS_USER_LIST: AtomicBool = AtomicBool::new(false);

pub fn is_favorite_relays_user_configured() -> bool {
    FAVORITE_RELAYS_IS_USER_LIST.load(Ordering::SeqCst)
}

pub fn set_favorite_relays_user_configured(is_user_list: bool) {
    FAVORITE_RELAYS_IS_USER_LIST.store(is_user_list, Ordering::SeqCst);
}

fn matches_relay_url_set(urls: &[String], expected: &[&str]) -> bool {
    if urls.is_empty() || expected.is_empty() {
        return false;
    }
    let norm = |s: &str| s.trim().trim_end_matches('/').to_ascii_lowercase();
    let got: HashSet<String> = urls.iter().map(|u| norm(u)).collect();
    let want: HashSet<String> = expected.iter().map(|u| norm(u)).collect();
    got == want
}

/// True if `urls` matches the exact historical default search relay set
/// (ignoring trailing slashes, ASCII case, and order).
pub fn is_legacy_default_search_relays(urls: &[String]) -> bool {
    matches_relay_url_set(urls, LEGACY_DEFAULT_SEARCH_RELAYS)
}

/// True if `urls` matches the current hardcoded default search relay set
/// (ignoring trailing slashes, ASCII case, and order).
pub fn is_default_search_relays(urls: &[String]) -> bool {
    matches_relay_url_set(urls, DEFAULT_SEARCH_RELAYS)
}

/// True if `urls` matches the hardcoded default favorite relay set
/// (ignoring trailing slashes, ASCII case, and order).
pub fn is_default_favorite_relays(urls: &[String]) -> bool {
    matches_relay_url_set(urls, DEFAULT_FAVORITE_RELAYS)
}

/// Default search relays to use when no kind 10007 is found
pub fn default_search_relays() -> Vec<String> {
    DEFAULT_SEARCH_RELAYS
        .iter()
        .map(|s| s.to_string())
        .collect()
}
/// Reset general relays to defaults (local change only)
pub fn reset_general_relays_to_default() {
    let mut metadata = USER_RELAY_METADATA.write();
    match metadata.as_mut() {
        Some(m) => m.relays = default_relays(),
        None => {
            *metadata = Some(RelayListMetadata {
                relays: default_relays(),
                dm_relays: default_dm_relays(),
                updated_at: 0,
                dm_relays_updated_at: 0,
            });
        }
    }
}
/// Reset DM relays to defaults (local change only)
pub fn reset_dm_relays_to_default() {
    let mut metadata = USER_RELAY_METADATA.write();
    match metadata.as_mut() {
        Some(m) => m.dm_relays = default_dm_relays(),
        None => {
            *metadata = Some(RelayListMetadata {
                relays: default_relays(),
                dm_relays: default_dm_relays(),
                updated_at: 0,
                dm_relays_updated_at: 0,
            });
        }
    }
}
/// Get the user's read-enabled relays (for discovering content)
/// Returns relays from kind 10002 with read flag set, or defaults if none configured
/// Reserved for future outbox model optimization
pub fn get_read_relays() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    let metadata = USER_RELAY_METADATA.read();
    match metadata.as_ref() {
        Some(m) => m
            .relays
            .iter()
            .filter(|r| r.read)
            .map(|r| r.url.clone())
            .collect(),
        None => DEFAULT_NIP65_RELAYS.iter().map(|s| s.to_string()).collect(),
    }
}
/// Get the user's write-enabled relays (for publishing content)
/// Returns relays from kind 10002 with write flag set, or defaults if none configured
pub fn get_write_relays() -> Vec<String> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e_url];
    }
    let metadata = USER_RELAY_METADATA.read();
    match metadata.as_ref() {
        Some(m) => m
            .relays
            .iter()
            .filter(|r| r.write)
            .map(|r| r.url.clone())
            .collect(),
        None => DEFAULT_NIP65_RELAYS.iter().map(|s| s.to_string()).collect(),
    }
}

/// Get only the user's kind 10050 DM relays (no fallback)
/// Used by ensure_dm_relays_connected for tiered fallback logic
pub fn get_dm_relays_10050_only() -> Vec<String> {
    let metadata = USER_RELAY_METADATA.read();
    match metadata.as_ref() {
        Some(m) if !m.dm_relays.is_empty() => m.dm_relays.clone(),
        _ => Vec::new(),
    }
}
