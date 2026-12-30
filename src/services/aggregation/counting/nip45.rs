use super::super::*;
use super::fetch::fetch_zap_receipt_counts;
use crate::stores::nostr_client::get_client;
use futures::join;
use std::time::Duration;
use universal_time::Instant;
use nostr::prelude::{EventId, Filter, Kind};
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Eq, Hash, PartialEq)]
struct Nip45CacheKey {
    relay_url: String,
    kind: u16,
}

/// NIP-45 support status for a relay
#[derive(Clone)]
struct Nip45SupportStatus {
    /// Whether relay supports COUNT
    supported: bool,
    /// When this status was recorded
    checked_at: Instant,
}

impl Nip45SupportStatus {
    fn new(supported: bool) -> Self {
        Self {
            supported,
            checked_at: Instant::now(),
        }
    }

    /// Negative results expire after 10 minutes (relay may have been updated)
    /// Positive results don't expire (once confirmed, unlikely to change)
    fn is_valid(&self) -> bool {
        if self.supported {
            true
        } else {
            self.checked_at.elapsed() < Duration::from_secs(600)
        }
    }
}

/// Maximum `(relay_url, kind)` entries tracked in the NIP-45 support cache.
const MAX_NIP45_SUPPORT_ENTRIES: usize = 512;

/// Cache for tracking which relays support NIP-45 COUNT
///
/// - `Nip45SupportStatus { supported: true }`: Relay supports COUNT (permanent)
/// - `Nip45SupportStatus { supported: false }`: Relay failed COUNT (TTL: 10 minutes)
/// - Not present: Unknown, needs testing
static NIP45_SUPPORT: OnceLock<Mutex<lru::LruCache<Nip45CacheKey, Nip45SupportStatus>>> =
    OnceLock::new();

/// Get or initialize the bounded NIP-45 support cache
fn get_nip45_cache() -> &'static Mutex<lru::LruCache<Nip45CacheKey, Nip45SupportStatus>> {
    NIP45_SUPPORT.get_or_init(|| {
        Mutex::new(lru::LruCache::new(
            NonZeroUsize::new(MAX_NIP45_SUPPORT_ENTRIES)
                .expect("MAX_NIP45_SUPPORT_ENTRIES > 0"),
        ))
    })
}

/// Attempt to get COUNT from relays that support NIP-45
///
/// This is a best-effort optimization - if no relays support COUNT or
/// all COUNT requests fail, returns None and caller should fall back
/// to full event fetch.
///
/// # Arguments
/// * `event_id` - The event to count interactions for
/// * `kind` - The interaction kind to count (Reaction, Repost, etc.)
/// * `timeout` - Short timeout for COUNT request (should be quick)
///
/// # Returns
/// * `Some(count)` - COUNT succeeded on at least one relay
/// * `None` - COUNT not supported or failed on all relays
async fn try_count_from_relays(event_id: &EventId, kind: Kind, timeout: Duration) -> Option<usize> {
    use futures::future::join_all;
    use nostr_sdk::relay::{RelayCapabilities, RelayStatus};

    let client = get_client()?;
    let filter = Filter::new().kind(kind).event(*event_id);
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let count_timeout = Duration::from_millis(timeout.as_millis().min(2000) as u64);

    let mut candidates = Vec::new();
    for (url, relay) in relays.into_iter() {
        if relay.status() != RelayStatus::Connected {
            continue;
        }
        let url_str = url.to_string();
        // Skip relays whose NIP-11 document explicitly omits NIP-45.
        if crate::stores::relay::nip11_info::advertises_nip(&url_str, 45) == Some(false) {
            continue;
        }
        let cache_key = Nip45CacheKey {
            relay_url: url_str,
            kind: kind.as_u16(),
        };
        let should_try = {
            let mut cache = get_nip45_cache().lock().unwrap_or_else(|poisoned| {
                log::warn!("NIP-45 cache mutex was poisoned, recovering");
                poisoned.into_inner()
            });
            match cache.get(&cache_key) {
                Some(status) if status.is_valid() => status.supported,
                Some(_) => {
                    cache.pop(&cache_key);
                    true
                }
                None => true,
            }
        };
        if should_try {
            candidates.push((url, relay, cache_key));
            if candidates.len() >= 5 {
                break;
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }

    // Fan out COUNT concurrently across candidate relays and take the maximum
    // reported total rather than returning the first (possibly partial) relay.
    let results = join_all(candidates.into_iter().map(|(url, relay, cache_key)| {
        let filter = filter.clone();
        async move {
            let res = relay.count_events(filter, count_timeout).await;
            (url, cache_key, res)
        }
    }))
    .await;

    let mut max_count: Option<usize> = None;
    let mut cache = get_nip45_cache().lock().unwrap_or_else(|poisoned| {
        log::warn!("NIP-45 cache mutex was poisoned, recovering");
        poisoned.into_inner()
    });
    for (url, cache_key, res) in results {
        match res {
            Ok(count) => {
                cache.put(cache_key, Nip45SupportStatus::new(true));
                log::debug!("COUNT from {}: {} events", url, count);
                max_count = Some(max_count.map_or(count, |cur| cur.max(count)));
            }
            Err(e) => {
                cache.put(cache_key, Nip45SupportStatus::new(false));
                log::debug!("COUNT failed on {}: {}", url, e);
            }
        }
    }
    max_count
}

/// Get interaction counts using COUNT when available, with fallback to full fetch
///
/// This is the COUNT-first strategy with silent fallback:
/// 1. Try COUNT on supporting relays (fast, low bandwidth)
/// 2. If COUNT unavailable, fall back to full event fetch
///
/// Note: COUNT only returns totals, not user's own reaction state.
/// User reaction state is determined separately via full fetch or cache.
pub async fn get_counts_with_count_fallback(
    event_id: &EventId,
    timeout: Duration,
) -> InteractionCounts {
    let mut counts = InteractionCounts::default();
    let mut zap_receipts_materialized = false;
    let (reactions, reposts, replies, zaps) = join!(
        try_count_from_relays(event_id, Kind::Reaction, timeout),
        async {
            let (kind6, kind16) = join!(
                try_count_from_relays(event_id, Kind::Repost, timeout),
                try_count_from_relays(event_id, Kind::GenericRepost, timeout)
            );
            match (kind6, kind16) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            }
        },
        async {
            let (text_notes, comments) = join!(
                try_count_from_relays(event_id, Kind::TextNote, timeout),
                try_count_from_relays(event_id, Kind::Comment, timeout)
            );
            match (text_notes, comments) {
                (Some(text_notes), Some(comments)) => Some(text_notes + comments),
                _ => None,
            }
        },
        try_count_from_relays(event_id, Kind::ZapReceipt, timeout),
    );
    let mut missing_reactions = false;
    let mut missing_reposts = false;
    let mut missing_replies = false;
    let mut missing_zaps = false;
    if let Some(count) = reactions {
        counts.likes = count;
    } else {
        missing_reactions = true;
    }
    if let Some(count) = reposts {
        counts.reposts = count;
    } else {
        missing_reposts = true;
    }
    if let Some(count) = replies {
        counts.replies = count;
    } else {
        missing_replies = true;
    }
    if let Some(count) = zaps {
        counts.zaps = count;
    } else {
        missing_zaps = true;
    }
    let needs_fallback = missing_reactions || missing_reposts || missing_replies;
    if needs_fallback {
        log::debug!(
            "COUNT incomplete for {}, using full fetch",
            event_id.to_hex()
        );
        if let Ok(batch_counts) = fetch_interaction_counts_batch(vec![*event_id], timeout).await
            && let Some(fetched) = batch_counts.get(&event_id.to_hex()) {
                counts = fetched.clone();
                zap_receipts_materialized = true;
            }
    }

    let needs_zap_details = !zap_receipts_materialized
        && (missing_zaps
            || (counts.zaps > 0 && (counts.user_zapped.is_none() || counts.zap_amount_sats == 0)));
    if needs_zap_details {
        log::debug!("Fetching zap receipt details for {}", event_id.to_hex());
        if let Ok(fetched) = fetch_zap_receipt_counts(event_id, timeout).await {
            counts.zaps = fetched.zaps;
            counts.zap_amount_sats = fetched.zap_amount_sats;
            counts.user_zapped = fetched.user_zapped;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nip45_support_cache_enforces_lru_bound() {
        let mut cache = lru::LruCache::new(NonZeroUsize::new(2).unwrap());
        let k1 = Nip45CacheKey {
            relay_url: "wss://r1.example".to_string(),
            kind: 7,
        };
        let k2 = Nip45CacheKey {
            relay_url: "wss://r2.example".to_string(),
            kind: 7,
        };
        let k3 = Nip45CacheKey {
            relay_url: "wss://r3.example".to_string(),
            kind: 7,
        };
        cache.put(k1.clone(), Nip45SupportStatus::new(true));
        cache.put(k2.clone(), Nip45SupportStatus::new(false));
        assert!(cache.get(&k1).is_some_and(|s| s.supported && s.is_valid()));
        cache.put(k3.clone(), Nip45SupportStatus::new(true));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
    }
}

