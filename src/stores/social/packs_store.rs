//! Starter Packs Store (Kind 39089)
//!
//! Reusable store for Nostr starter packs — curated lists of profiles for discovery.
//! Designed for use by /packs and other features (e.g., /news).

use lru::LruCache;
use nostr_sdk::prelude::*;
use std::num::NonZeroUsize;
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

/// Starter pack kind (addressable event)
pub const STARTER_PACK_KIND: u16 = 39089;

/// Cache size for packs
const PACK_CACHE_SIZE: usize = 100;

/// A parsed starter pack
#[derive(Clone, Debug, PartialEq)]
pub struct StarterPack {
    pub event: nostr::event::Event,
    pub event_id: String,
    pub name: String,
    pub description: Option<String>,
    pub image_url: Option<String>,
    pub author_pubkey: String,
    pub members: Vec<PackMember>,
    pub d_tag: String,
    pub naddr: String,
    pub created_at: u64,
}

/// A member of a starter pack
#[derive(Clone, Debug, PartialEq)]
pub struct PackMember {
    pub pubkey: String,
    pub relay_hint: Option<String>,
}

/// Pack cache keyed by naddr
pub static PACKS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, StarterPack>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(PACK_CACHE_SIZE).unwrap()))
    });

// ── Parsing ──────────────────────────────────────────────────────────

impl StarterPack {
    /// Parse a kind 39089 event into a StarterPack
    pub fn from_event(event: &nostr::event::Event) -> Option<Self> {
        if event.kind.as_u16() != STARTER_PACK_KIND {
            return None;
        }

        let d_tag = event.tags.identifier()?.to_string();

        let name = event
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("title"))
            .and_then(|t| t.as_slice().get(1).map(|s| s.to_string()))
            .unwrap_or_else(|| "Untitled Pack".to_string());

        let description = event
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("description"))
            .and_then(|t| t.as_slice().get(1).map(|s| s.to_string()))
            .filter(|s| !s.is_empty());

        let image_url = event
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("image"))
            .and_then(|t| t.as_slice().get(1).map(|s| s.to_string()))
            .filter(|s| crate::utils::validation::is_valid_http_url(s));

        let mut seen_members: std::collections::HashSet<String> = std::collections::HashSet::new();
        let members: Vec<PackMember> = event
            .tags
            .iter()
            .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
            .filter_map(|t| {
                let slice = t.as_slice();
                let pk_str = slice.get(1)?;
                // Validate as proper hex public key and deduplicate by canonical lowercase hex.
                let pk = PublicKey::from_hex(pk_str).ok()?;
                let pubkey = pk.to_hex();
                if !seen_members.insert(pubkey.clone()) {
                    return None;
                }
                let relay_hint = slice
                    .get(2)
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty());
                Some(PackMember { pubkey, relay_hint })
            })
            .collect();

        let naddr = Coordinate::new(Kind::Custom(STARTER_PACK_KIND), event.pubkey)
            .identifier(&d_tag)
            .to_bech32()
            .ok()?;

        Some(StarterPack {
            event: event.clone(),
            event_id: event.id.to_hex(),
            name,
            description,
            image_url,
            author_pubkey: event.pubkey.to_hex(),
            members,
            d_tag,
            naddr,
            created_at: event.created_at.as_secs(),
        })
    }
}

// ── Cache ────────────────────────────────────────────────────────────

/// Get a pack from cache by naddr
pub fn get_cached_pack(naddr: &str) -> Option<StarterPack> {
    PACKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(naddr)
        .cloned()
}

/// Cache a pack (only if newer than existing)
pub fn cache_pack(pack: &StarterPack) {
    let mut cache = PACKS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let should_insert = cache
        .peek(&pack.naddr)
        .is_none_or(|existing| pack.created_at > existing.created_at);
    if should_insert {
        cache.put(pack.naddr.clone(), pack.clone());
    }
}

/// Cache multiple packs (only if newer than existing)
fn cache_packs(packs: &[StarterPack]) {
    let mut cache = PACKS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for pack in packs {
        let should_insert = cache
            .peek(&pack.naddr)
            .is_none_or(|existing| pack.created_at > existing.created_at);
        if should_insert {
            cache.put(pack.naddr.clone(), pack.clone());
        }
    }
}

// ── Fetching ─────────────────────────────────────────────────────────

/// Deduplicate addressable kind-39089 starter pack events by
/// `(author_pubkey, d_tag)` keeping the newest `created_at` (tie-breaking on
/// lowest `EventId` per NIP-01), drop 0-member spam packs, sort newest-first,
/// and apply an optional result cap.
fn dedupe_and_filter_packs(
    events: Vec<nostr::event::Event>,
    limit: Option<usize>,
) -> Vec<StarterPack> {
    let mut best_by_coord: std::collections::HashMap<(String, String), StarterPack> =
        std::collections::HashMap::new();
    for event in &events {
        let Some(pack) = StarterPack::from_event(event) else {
            continue;
        };
        if pack.members.is_empty() {
            continue;
        }
        let key = (pack.author_pubkey.clone(), pack.d_tag.clone());
        let replace = match best_by_coord.get(&key) {
            None => true,
            Some(existing) => {
                pack.created_at > existing.created_at
                    || (pack.created_at == existing.created_at && pack.event_id < existing.event_id)
            }
        };
        if replace {
            best_by_coord.insert(key, pack);
        }
    }
    let mut packs: Vec<StarterPack> = best_by_coord.into_values().collect();
    packs.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    if let Some(max) = limit {
        packs.truncate(max);
    }
    packs
}

/// Fetch recent starter packs (global discovery)
pub async fn fetch_starter_packs(limit: usize) -> StdResult<Vec<StarterPack>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(STARTER_PACK_KIND))
        .limit(limit.saturating_mul(2).max(limit));

    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(15)).await;

    match result {
        Ok(events) => {
            let packs = dedupe_and_filter_packs(events, Some(limit));
            cache_packs(&packs);
            log::info!("Fetched {} starter packs", packs.len());
            Ok(packs)
        }
        Err(e) => {
            log::error!("Failed to fetch starter packs: {}", e);
            Err(e)
        }
    }
}

/// Fetch packs by a specific author
pub async fn fetch_packs_by_author(
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<Vec<StarterPack>, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::Custom(STARTER_PACK_KIND))
        .author(pubkey)
        .limit(limit.saturating_mul(2).max(limit));

    let events =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
            .await?;

    let packs = dedupe_and_filter_packs(events, Some(limit));
    cache_packs(&packs);
    Ok(packs)
}

/// Fetch packs that contain a specific pubkey as a member
pub async fn fetch_packs_containing_pubkey(
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<Vec<StarterPack>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(STARTER_PACK_KIND))
        .custom_tag(SingleLetterTag::from_char('p').unwrap(), pubkey_hex)
        .limit(limit.saturating_mul(2).max(limit));

    let events =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
            .await?;

    let packs = dedupe_and_filter_packs(events, Some(limit));
    cache_packs(&packs);
    Ok(packs)
}

/// Fetch packs created by users the current user follows
pub async fn fetch_packs_from_following(
    contact_pubkeys: &[String],
    limit: usize,
) -> StdResult<Vec<StarterPack>, String> {
    if contact_pubkeys.is_empty() {
        return Ok(Vec::new());
    }

    let authors: Vec<PublicKey> = contact_pubkeys
        .iter()
        .filter_map(|pk| PublicKey::from_hex(pk).ok())
        .collect();

    if authors.is_empty() {
        return Ok(Vec::new());
    }

    let filter = Filter::new()
        .kind(Kind::Custom(STARTER_PACK_KIND))
        .authors(authors)
        .limit(limit.saturating_mul(2).max(limit));

    let events =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(15))
            .await?;

    let packs = dedupe_and_filter_packs(events, Some(limit));
    cache_packs(&packs);
    Ok(packs)
}

/// Fetch a single pack by naddr (cache-first), selecting the newest version
/// by `(created_at, Reverse(id))` across all responding relays.
pub async fn fetch_pack_by_naddr(naddr: &str) -> StdResult<Option<StarterPack>, String> {
    if let Some(cached) = get_cached_pack(naddr) {
        return Ok(Some(cached));
    }

    let coord = Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;

    let filter = Filter::new()
        .kind(Kind::Custom(STARTER_PACK_KIND))
        .author(coord.public_key)
        .identifier(&coord.identifier);

    let events =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
            .await?;

    if let Some(event) = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        && let Some(pack) = StarterPack::from_event(event) {
            cache_pack(&pack);
            return Ok(Some(pack));
        }

    Ok(None)
}

/// Batch-fetch multiple starter packs by `naddr1...` in a single relay REQ,
/// returning cached entries immediately and hydrating any cache misses together.
pub async fn fetch_packs_by_naddrs(naddrs: &[&str]) -> StdResult<Vec<StarterPack>, String> {
    if naddrs.is_empty() {
        return Ok(Vec::new());
    }
    let mut results = Vec::new();
    let mut missing_filters = Vec::new();
    let mut expected_coords = std::collections::HashSet::new();
    for raw in naddrs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(cached) = get_cached_pack(trimmed) {
            results.push(cached);
            continue;
        }
        if let Ok(coord) = Coordinate::from_bech32(trimmed) {
            expected_coords.insert((coord.public_key.to_hex(), coord.identifier.clone()));
            missing_filters.push(
                Filter::new()
                    .kind(Kind::Custom(STARTER_PACK_KIND))
                    .author(coord.public_key)
                    .identifier(&coord.identifier),
            );
        }
    }
    if !missing_filters.is_empty() {
        let Some(client) = crate::stores::nostr_client::get_client() else {
            return Ok(results);
        };
        let events = crate::stores::nostr_client::fetch_with_client(
            &client,
            crate::stores::nostr_client::FetchTarget::Auto(missing_filters),
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        .map_err(|e| format!("Failed to batch fetch starter packs: {e}"))?;
        let fetched = dedupe_and_filter_packs(events, None);
        for pack in fetched {
            if expected_coords.contains(&(pack.author_pubkey.clone(), pack.d_tag.clone())) {
                cache_pack(&pack);
                results.push(pack);
            }
        }
    }
    Ok(results)
}

// ── Publishing ───────────────────────────────────────────────────────

/// Generate a 12-character random alphanumeric d-tag
pub fn generate_d_tag() -> String {
    use rand::{self, Rng};
    const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..12)
        .map(|_| {
            let idx = rng.gen_range(0..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect()
}

/// Publish a starter pack (create or update)
///
/// For create: pass `None` for `d_tag` to auto-generate.
/// For update: pass the existing d-tag.
/// Returns the naddr of the published pack.
pub async fn publish_starter_pack(
    name: &str,
    description: Option<&str>,
    image_url: Option<&str>,
    members: &[PackMember],
    d_tag: Option<&str>,
) -> StdResult<String, String> {
    let d = d_tag.map(|s| s.to_string()).unwrap_or_else(generate_d_tag);

    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&d),
        Tag::custom("title", vec![name]),
        Tag::custom("alt", vec!["Starter pack"]),
    ];

    if let Some(desc) = description
        && !desc.is_empty() {
            tags.push(Tag::custom("description", vec![desc]));
        }

    if let Some(img) = image_url
        && crate::utils::validation::is_valid_http_url(img)
        && let Ok(url) = Url::parse(img)
    {
        tags.push(Tag::custom("image", vec![url.to_string()]));
    }

    let mut seen_member_pks: std::collections::HashSet<String> = std::collections::HashSet::new();
    for member in members {
        let pk = PublicKey::from_hex(&member.pubkey)
            .map_err(|e| format!("Invalid member pubkey {}: {}", member.pubkey, e))?;
        if !seen_member_pks.insert(pk.to_hex()) {
            continue;
        }
        if let Some(ref hint) = member.relay_hint {
            let relay_url = nostr::types::url::RelayUrl::parse(hint).ok();
            tags.push(Tag::from(Nip01Tag::PublicKey {
                public_key: pk,
                relay_hint: relay_url,
            }));
        } else {
            tags.push(Tag::public_key(pk));
        }
    }

    // 0.45: EventBuilder::allow_self_tagging() was removed — self `p` tags
    // are never discarded anymore, so no opt-in is needed.
    let builder = EventBuilder::new(Kind::Custom(STARTER_PACK_KIND), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign starter pack: {}", e))?;

    crate::stores::publish_queue::enqueue_and_await(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Pack,
        None,
        std::collections::HashMap::new(),
    )
    .await?;

    if let Some(pack) = StarterPack::from_event(&event) {
        cache_pack(&pack);
        log::info!(
            "Starter pack published: {} ({} members)",
            pack.naddr,
            pack.members.len(),
        );
        return Ok(pack.naddr);
    }

    let pubkey = crate::stores::nostr_client::get_cached_pubkey()?;
    let naddr =
        crate::stores::nostr_client::make_naddr_with_hints(STARTER_PACK_KIND, &pubkey, &d).await?;
    Ok(naddr)
}

/// Delete a starter pack (NIP-09)
pub async fn delete_starter_pack(pack: &StarterPack) -> StdResult<(), String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if pack.author_pubkey != current_pubkey {
        return Err("You can only delete your own packs".to_string());
    }

    let author_pk = PublicKey::from_hex(&pack.author_pubkey)
        .map_err(|e| format!("Invalid author pubkey: {}", e))?;

    let coord = Coordinate::new(Kind::Custom(STARTER_PACK_KIND), author_pk).identifier(&pack.d_tag);

    let deletion_request = EventDeletionRequest::new().coordinate(coord);
    let builder = deletion_request.into_event_builder();

    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Pack,
    )
    .await
    .map_err(|e| format!("Failed to sign starter pack deletion: {}", e))?;

    PACKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&pack.naddr);
    log::info!("Starter pack deleted: {}", pack.naddr);
    Ok(())
}

/// Fetch recent posts from pack members (reusable for /news and /packs detail).
/// Returns raw events — caller converts to FeedItems via `process_events_to_feed_items`.
pub async fn fetch_pack_member_posts(
    pack: &StarterPack,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<nostr::event::Event>, String> {
    let authors: Vec<PublicKey> = pack
        .members
        .iter()
        .filter_map(|m| PublicKey::from_hex(&m.pubkey).ok())
        .collect();

    if authors.is_empty() {
        return Ok(Vec::new());
    }

    let mut filter = Filter::new()
        .kinds([Kind::TextNote, Kind::Repost, Kind::GenericRepost])
        .authors(authors)
        .limit(limit);

    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts.saturating_sub(1)));
    }

    let mut events = crate::stores::nostr_client::fetch_events_from_connected_relays(
        filter,
        Duration::from_secs(10),
    )
    .await?;

    events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(events)
}

/// Follow all members of a pack that the user isn't already following.
/// Returns the count of newly followed users.
pub async fn follow_all_pack_members(pack: &StarterPack) -> StdResult<usize, String> {
    let member_pubkeys: Vec<String> = pack.members.iter().map(|m| m.pubkey.clone()).collect();
    if member_pubkeys.is_empty() {
        return Ok(0);
    }
    crate::stores::nostr_client::follow_users_batch(member_pubkeys).await
}
