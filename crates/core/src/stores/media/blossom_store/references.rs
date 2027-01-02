//! Local Nostr DB reference inspector ("Where Is This Used?"), encrypted blob
//! awareness, and Blossom HLS (`.m3u8`) bundle dependency parser per
//! `/home/patrick/blossom/implementations/hls-video-formatting.md`.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, FromBech32, Kind, PublicKey};

use super::{is_valid_sha256, MediaItem};
use crate::stores::{auth_store, nostr_client};

/// Set of lowercase SHA-256 hashes referenced in the user's local Nostr DB
/// events (powers the `"Unused"` filter and deletion warning badge).
pub static REFERENCED_BLOBS: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);

/// Maximum parsed `.m3u8` playlists cached in memory.
const MAX_HLS_SEGMENTS_CACHE_ENTRIES: usize = 256;

/// Content-addressed cache mapping HLS `.m3u8` playlist SHA-256 (lowercase hex)
/// to its parsed relative segment/variant SHA-256 hashes.
static HLS_SEGMENTS_CACHE: LazyLock<Mutex<lru::LruCache<String, Vec<String>>>> =
    LazyLock::new(|| {
        Mutex::new(lru::LruCache::new(
            NonZeroUsize::new(MAX_HLS_SEGMENTS_CACHE_ENTRIES)
                .expect("MAX_HLS_SEGMENTS_CACHE_ENTRIES > 0"),
        ))
    });

fn cache_hls_segments_into(
    cache: &mut lru::LruCache<String, Vec<String>>,
    playlist_sha256: &str,
    bytes: &[u8],
) -> Vec<String> {
    let segments = std::str::from_utf8(bytes)
        .map(parse_hls_playlist_hashes)
        .unwrap_or_default();
    let key = playlist_sha256.to_ascii_lowercase();
    cache.put(key, segments.clone());
    segments
}

/// Look up cached parsed HLS segment hashes for a content-addressed `.m3u8` blob.
pub fn get_cached_hls_segments(playlist_sha256: &str) -> Option<Vec<String>> {
    let key = playlist_sha256.to_ascii_lowercase();
    HLS_SEGMENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
}

/// Parse UTF-8 HLS `.m3u8` bytes into segment SHA-256 hashes and cache by playlist SHA-256.
pub fn cache_hls_segments_from_bytes(playlist_sha256: &str, bytes: &[u8]) -> Vec<String> {
    let mut cache = HLS_SEGMENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache_hls_segments_into(&mut cache, playlist_sha256, bytes)
}

/// Clear cached parsed HLS segment lists (called at logout).
pub fn clear_hls_segments_cache() {
    HLS_SEGMENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlobReferenceKind {
    Profile,
    Note,
    Photo,
    Video,
    Article,
    Bookmark,
    EncryptedDm,
    HlsPlaylist,
}

impl BlobReferenceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::Note => "Note",
            Self::Photo => "Photo",
            Self::Video => "Video",
            Self::Article => "Article",
            Self::Bookmark => "Bookmark",
            Self::EncryptedDm => "Encrypted Message",
            Self::HlsPlaylist => "HLS Playlist",
        }
    }
}

/// A local Nostr event or HLS playlist referencing a Blossom blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobReference {
    pub event_id: String,
    pub kind: BlobReferenceKind,
    pub snippet: String,
    pub created_at: u64,
}

/// Extract all 64-hex SHA-256 hashes mentioned inside an event's content or tags.
fn extract_hashes_from_event(event: &nostr::event::Event, out: &mut HashSet<String>) {
    extract_hashes_from_str(&event.content, out);
    for tag in event.tags.iter() {
        for field in tag.as_slice() {
            extract_hashes_from_str(field, out);
        }
    }
}

fn extract_hashes_from_str(text: &str, out: &mut HashSet<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 64 <= bytes.len() {
        if bytes[i].is_ascii_hexdigit()
            && (i == 0 || !bytes[i - 1].is_ascii_hexdigit())
            && bytes[i..i + 64].iter().all(u8::is_ascii_hexdigit)
            && (i + 64 == bytes.len() || !bytes[i + 64].is_ascii_hexdigit())
        {
            if let Ok(s) = std::str::from_utf8(&bytes[i..i + 64]) {
                out.insert(s.to_ascii_lowercase());
            }
            i += 64;
            continue;
        }
        i += 1;
    }
}

fn classify_event_kind(kind: Kind) -> BlobReferenceKind {
    match kind.as_u16() {
        0 => BlobReferenceKind::Profile,
        20 => BlobReferenceKind::Photo,
        21 | 22 | 34235 | 34236 => BlobReferenceKind::Video,
        30023 => BlobReferenceKind::Article,
        39701 => BlobReferenceKind::Bookmark,
        14 | 15 | 445 => BlobReferenceKind::EncryptedDm,
        _ => BlobReferenceKind::Note,
    }
}

/// Scan the active user's local Nostr DB events to compute `(referenced_hashes,
/// encrypted_blob_hashes)` in one instant local query (zero network).
pub async fn scan_all_referenced_hashes() -> (HashSet<String>, HashSet<String>) {
    let mut referenced = HashSet::new();
    let mut encrypted = HashSet::new();
    let Some(client) = nostr_client::get_client() else {
        return (referenced, encrypted);
    };
    let Some(pk_str) = auth_store::get_pubkey() else {
        return (referenced, encrypted);
    };
    let Ok(pk) = PublicKey::from_bech32(&pk_str).or_else(|_| PublicKey::from_hex(&pk_str)) else {
        return (referenced, encrypted);
    };
    let filter = Filter::new()
        .author(pk)
        .kinds([
            Kind::Metadata,
            Kind::TextNote,
            Kind::from(20),
            Kind::from(21),
            Kind::from(22),
            Kind::LongFormTextNote,
            Kind::WebBookmark,
            Kind::from(15),
            Kind::from(445),
        ])
        .limit(500);
    if let Ok(events) = client.database().query(filter).await {
        for ev in events {
            let mut ev_hashes = HashSet::new();
            extract_hashes_from_event(&ev, &mut ev_hashes);
            let is_enc = matches!(ev.kind.as_u16(), 14 | 15 | 445)
                || ev.tags.iter().any(|t| {
                    let s = t.as_slice();
                    s.first().map(String::as_str) == Some("encryption-algorithm")
                        || s.first().map(String::as_str) == Some("nonce")
                });
            for h in ev_hashes {
                if is_enc {
                    encrypted.insert(h.clone());
                }
                referenced.insert(h);
            }
        }
    }
    (referenced, encrypted)
}

/// Find every local Nostr event (and parent HLS `.m3u8` playlist) that
/// references `sha256` (powers the Blob Detail Sheet's "Where Is This Used?"
/// inspector and deletion safety guard).
pub async fn find_blob_references(sha256: &str) -> Vec<BlobReference> {
    let needle = sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256(&needle) {
        return Vec::new();
    }
    let mut refs = Vec::new();

    // Check parent HLS playlists in inventory first.
    for parent in find_hls_parent_playlists(&needle, &super::inventory::MEDIA_ITEMS.peek()) {
        refs.push(BlobReference {
            event_id: parent.sha256.clone(),
            kind: BlobReferenceKind::HlsPlaylist,
            snippet: format!("HLS playlist ({} segments)", parent.hls_segments.len()),
            created_at: parent.uploaded,
        });
    }

    let Some(client) = nostr_client::get_client() else {
        return refs;
    };
    let Some(pk_str) = auth_store::get_pubkey() else {
        return refs;
    };
    let Ok(pk) = PublicKey::from_bech32(&pk_str).or_else(|_| PublicKey::from_hex(&pk_str)) else {
        return refs;
    };
    let filter = Filter::new()
        .author(pk)
        .kinds([
            Kind::Metadata,
            Kind::TextNote,
            Kind::from(20),
            Kind::from(21),
            Kind::from(22),
            Kind::LongFormTextNote,
            Kind::WebBookmark,
            Kind::from(15),
        ])
        .limit(500);
    if let Ok(events) = client.database().query(filter).await {
        for ev in events {
            let mut hashes = HashSet::new();
            extract_hashes_from_event(&ev, &mut hashes);
            if hashes.contains(&needle) {
                let snippet: String = ev
                    .content
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("(media event)")
                    .chars()
                    .take(96)
                    .collect();
                refs.push(BlobReference {
                    event_id: ev.id.to_hex(),
                    kind: classify_event_kind(ev.kind),
                    snippet,
                    created_at: ev.created_at.as_secs(),
                });
            }
        }
    }
    refs.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
    refs
}

/// Parse relative `<sha256>[.<ext>]` references inside a Blossom HLS `.m3u8`
/// playlist per Blossom HLS formatting conventions.
pub fn parse_hls_playlist_hashes(m3u8_text: &str) -> Vec<String> {
    let mut hashes = Vec::new();
    for line in m3u8_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(hash) = nostr_blossom::bud03::extract_sha256(trimmed) {
            let hex = hash.to_string().to_ascii_lowercase();
            if !hashes.contains(&hex) {
                hashes.push(hex);
            }
        }
    }
    hashes
}

/// Find any HLS `.m3u8` playlists in `items` that reference `segment_sha256`.
pub fn find_hls_parent_playlists<'a>(
    segment_sha256: &str,
    items: &'a [MediaItem],
) -> Vec<&'a MediaItem> {
    items
        .iter()
        .filter(|item| {
            item.is_hls_playlist()
                && item
                    .hls_segments
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(segment_sha256))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_relative_sha256_segments_from_hls_playlist() {
        let playlist = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:10
#EXTINF:10.000,
b82fcf4dbcec2d8fab7d94bdd48b070aa6e74d7240b1965a0b28c128d6858477.ts
#EXTINF:10.000,
cd2a98d055eef5ec3aca73bd136a40340539138da73144d589d9de5a3a52149a.ts
#EXT-X-ENDLIST
";
        let hashes = parse_hls_playlist_hashes(playlist);
        assert_eq!(hashes.len(), 2);
        assert_eq!(
            hashes[0],
            "b82fcf4dbcec2d8fab7d94bdd48b070aa6e74d7240b1965a0b28c128d6858477"
        );
        assert_eq!(
            hashes[1],
            "cd2a98d055eef5ec3aca73bd136a40340539138da73144d589d9de5a3a52149a"
        );
    }

    #[test]
    fn hls_segments_cache_enforces_lru_bound() {
        let mut cache = lru::LruCache::new(NonZeroUsize::new(2).unwrap());
        let playlist = b"#EXTM3U\nb82fcf4dbcec2d8fab7d94bdd48b070aa6e74d7240b1965a0b28c128d6858477.ts\n";
        cache_hls_segments_into(&mut cache, "AAA", playlist);
        cache_hls_segments_into(&mut cache, "BBB", playlist);
        assert!(cache.get("aaa").is_some());
        cache_hls_segments_into(&mut cache, "CCC", playlist);
        assert_eq!(cache.len(), 2);
        assert!(cache.get("aaa").is_some());
        assert!(cache.get("bbb").is_none());
        assert!(cache.get("ccc").is_some());
    }
}
