//! Local-first reading position memory for NIP-23 long-form articles.
//!
//! Stores a bounded, pubkey-scoped ring buffer (max 24 entries) in
//! `platform::storage` so readers can pick up long essays right where they
//! left off and see a "Continue Reading" shelf inside `/articles`.

use nostrblue_protocol::CompactSortExt;
use crate::platform::{storage, timestamp};
use crate::stores::auth_store;
use serde::{Deserialize, Serialize};

const MAX_PROGRESS_ENTRIES: usize = 24;
const COMPLETED_THRESHOLD_PCT: u8 = 92;

/// Stored reading checkpoint for a single NIP-23 addressable article.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArticleReadingProgress {
    /// Canonical `30023:<pubkey>:<d>` coordinate.
    pub coordinate: String,
    /// Shareable NIP-19 `naddr1...` string.
    pub naddr: String,
    pub title: String,
    pub author_pubkey: String,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub read_time_mins: usize,
    /// Scroll progress percentage (`0..=100`).
    pub scroll_pct: u8,
    /// Unix timestamp (seconds) of the last reading update.
    pub updated_at: u64,
}

impl ArticleReadingProgress {
    /// Whether this entry belongs on the "Continue Reading" shelf.
    pub fn is_in_progress(&self) -> bool {
        (4..COMPLETED_THRESHOLD_PCT).contains(&self.scroll_pct)
    }

    #[cfg(test)]
    pub fn is_completed(&self) -> bool {
        self.scroll_pct >= COMPLETED_THRESHOLD_PCT
    }
}

fn storage_key() -> String {
    match auth_store::get_pubkey()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
    {
        Some(pk) => format!("nostr.blue/article_progress/{pk}"),
        None => "nostr.blue/article_progress/anon".to_string(),
    }
}

fn load_entries() -> Vec<ArticleReadingProgress> {
    storage::get::<Vec<ArticleReadingProgress>>(&storage_key()).unwrap_or_default()
}

fn store_entries(entries: &[ArticleReadingProgress]) {
    let _ = storage::set(&storage_key(), &entries);
}

/// Record or update a reading progress checkpoint for an article coordinate.
pub fn save_progress(mut entry: ArticleReadingProgress) {
    if entry.coordinate.trim().is_empty() {
        return;
    }
    entry.scroll_pct = entry.scroll_pct.min(100);
    if entry.updated_at == 0 {
        entry.updated_at = timestamp::now_secs();
    }
    let mut entries = load_entries();
    entries.retain(|e| e.coordinate != entry.coordinate);
    entries.insert(0, entry);
    entries.truncate(MAX_PROGRESS_ENTRIES);
    store_entries(&entries);
}

/// Look up stored progress for a specific `30023:<pubkey>:<d>` coordinate.
pub fn get_progress(coordinate: &str) -> Option<ArticleReadingProgress> {
    load_entries()
        .into_iter()
        .find(|e| e.coordinate == coordinate)
}

/// Return all stored reading entries as a coordinate -> scroll_pct map (for card progress bars).
pub fn progress_map() -> std::collections::HashMap<String, u8> {
    load_entries()
        .into_iter()
        .map(|e| (e.coordinate, e.scroll_pct))
        .collect()
}

/// Return in-progress articles sorted most-recently-read first for the Reading List shelf.
pub fn list_continue_reading() -> Vec<ArticleReadingProgress> {
    let mut entries: Vec<ArticleReadingProgress> = load_entries()
        .into_iter()
        .filter(ArticleReadingProgress::is_in_progress)
        .collect();
    entries.sort_compact_by_key(|e| std::cmp::Reverse(e.updated_at));
    entries
}

/// Remove an article from local reading progress history.
pub fn dismiss_progress(coordinate: &str) {
    let mut entries = load_entries();
    let before = entries.len();
    entries.retain(|e| e.coordinate != coordinate);
    if entries.len() != before {
        store_entries(&entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_progress_and_completed_thresholds() {
        let mut p = ArticleReadingProgress {
            coordinate: "30023:abc:slug".to_string(),
            naddr: "naddr1test".to_string(),
            title: "Essay".to_string(),
            author_pubkey: "abc".to_string(),
            image: None,
            read_time_mins: 6,
            scroll_pct: 3,
            updated_at: 100,
        };
        assert!(!p.is_in_progress());
        assert!(!p.is_completed());
        p.scroll_pct = 42;
        assert!(p.is_in_progress());
        assert!(!p.is_completed());
        p.scroll_pct = 95;
        assert!(!p.is_in_progress());
        assert!(p.is_completed());
    }
}
