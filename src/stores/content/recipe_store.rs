//! Recipe Store
//! Handles Kind 30023 recipes with `nostrcooking` tag - caching, filtering, and publishing
//!
//! Recipe store for Kind 30023 recipe events
use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use lru::LruCache;
use crate::stores::publish_queue::types::QueueEventType;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::num::NonZeroUsize;
use std::time::Duration;
type StdResult<T, E> = std::result::Result<T, E>;
use crate::utils::recipe::{
    extract_metadata, is_recipe_event, parse_recipe, ParsedRecipe, RecipeMetadata,
    RECIPE_TAG_PREFIX, RECIPE_TAG_PREFIXES, RECIPE_TAG_PREFIX_ALT,
};
/// Recipe events use Kind 30023 (long-form content)
pub const KIND_RECIPE: u16 = 30023;
/// Cache sizes
const RECIPE_CACHE_SIZE: usize = 200;
/// A cached recipe with both parsed content and metadata
#[derive(Clone, Debug, PartialEq)]
pub struct CachedRecipe {
    pub event: NostrEvent,
    pub metadata: RecipeMetadata,
    pub parsed: Option<ParsedRecipe>,
    pub naddr: String,
    pub a_tag: String,
}
/// Recipe cache (keyed by a_tag: "30023:pubkey:d_tag")
pub static RECIPES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, CachedRecipe>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(RECIPE_CACHE_SIZE).unwrap())));
/// Active user's encrypted Recipe Keepers (`kind 30078`, `d = "nostr.blue/kitchen-keepers"`).
pub static KITCHEN_KEEPERS: GlobalSignal<nostrblue_protocol::recipes::cookbook_export::KitchenKeepers> =
    GlobalSignal::new(nostrblue_protocol::recipes::cookbook_export::KitchenKeepers::default);
/// Whether Recipe Keepers have completed verified remote hydration for the active session.
pub static KITCHEN_KEEPERS_HYDRATED: GlobalSignal<bool> = GlobalSignal::new(|| false);
static KITCHEN_KEEPERS_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
static KITCHEN_KEEPERS_HYDRATED_GEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// Get a recipe from cache by a_tag
pub fn get_cached_recipe(a_tag: &str) -> Option<CachedRecipe> {
    RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(a_tag).cloned()
}
/// Get a recipe from cache by naddr (resolving canonical `(kind, pubkey, d)` coordinate
/// so relay-hinted `naddr1…` strings hit the same cache entry).
pub fn get_cached_recipe_by_naddr(naddr: &str) -> Option<CachedRecipe> {
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(naddr) {
        let a_tag = format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
        if let Some(hit) = get_cached_recipe(&a_tag) {
            return Some(hit);
        }
    }
    let cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, r)| r.naddr == naddr)
        .map(|(_, r)| r.clone())
}
/// Cache a recipe, keeping the newest revision per `a_tag`.
pub fn cache_recipe(recipe: CachedRecipe) {
    let mut cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&recipe.a_tag)
        && existing.event.created_at > recipe.event.created_at
    {
        return;
    }
    cache.put(recipe.a_tag.clone(), recipe);
}
/// Cache multiple recipes, keeping the newest revision per `a_tag`.
pub fn cache_recipes(recipes: &[CachedRecipe]) {
    let mut cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for recipe in recipes {
        if let Some(existing) = cache.peek(&recipe.a_tag)
            && existing.event.created_at > recipe.event.created_at
        {
            continue;
        }
        cache.put(recipe.a_tag.clone(), recipe.clone());
    }
}

/// Deduplicate addressable Kind `30023` recipe events by `(pubkey, d_tag)` (`a_tag`),
/// strictly keeping the newest `created_at` per coordinate.
fn dedup_recipe_events(events: &[NostrEvent]) -> Vec<CachedRecipe> {
    let mut by_coord: std::collections::HashMap<String, CachedRecipe> =
        std::collections::HashMap::new();
    for event in events {
        let Some(recipe) = parse_recipe_event(event) else {
            continue;
        };
        let replace = by_coord
            .get(&recipe.a_tag)
            .is_none_or(|prev| recipe.event.created_at > prev.event.created_at);
        if replace {
            by_coord.insert(recipe.a_tag.clone(), recipe);
        }
    }
    let mut recipes: Vec<CachedRecipe> = by_coord.into_values().collect();
    recipes.sort_compact_by_key(|b| std::cmp::Reverse(b.event.created_at));
    recipes
}
/// Get all cached recipes
pub fn get_all_cached_recipes() -> Vec<CachedRecipe> {
    let cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, r)| r.clone()).collect()
}
/// Clear recipe cache
pub fn clear_cache() {
    RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    KITCHEN_KEEPERS_HYDRATED_GEN.store(0, std::sync::atomic::Ordering::Release);
    if dioxus::core::Runtime::try_current().is_some() {
        *KITCHEN_KEEPERS.write() =
            nostrblue_protocol::recipes::cookbook_export::KitchenKeepers::default();
        *KITCHEN_KEEPERS_HYDRATED.write() = false;
    }
}
/// Parse a Kind 30023 event into a CachedRecipe
pub fn parse_recipe_event(event: &NostrEvent) -> Option<CachedRecipe> {
    if event.kind.as_u16() != KIND_RECIPE {
        return None;
    }
    if !is_recipe_event(event) {
        return None;
    }
    let metadata = extract_metadata(event);
    let d_tag = event.tags.identifier()?;
    let a_tag = format!("{}:{}:{}", KIND_RECIPE, event.pubkey.to_hex(), d_tag);
    let naddr = match Coordinate::new(Kind::LongFormTextNote, event.pubkey)
        .identifier(d_tag)
        .to_bech32()
    {
        Ok(n) => n,
        Err(_) => return None,
    };
    let parsed = parse_recipe(&event.content)
        .ok()
        .or_else(|| {
            let lenient = crate::utils::recipe::parse_recipe_lenient(&event.content);
            (!lenient.ingredients.is_empty() || !lenient.directions.is_empty()).then_some(lenient)
        });
    Some(CachedRecipe {
        event: event.clone(),
        metadata,
        parsed,
        naddr,
        a_tag,
    })
}
/// Build filters for all recipes (one per supported prefix)
pub fn recipes_filters(limit: usize) -> Vec<Filter> {
    RECIPE_TAG_PREFIXES
        .iter()
        .map(|prefix| {
            Filter::new()
                .kind(Kind::LongFormTextNote)
                .hashtag(*prefix)
                .limit(limit)
        })
        .collect()
}
/// Build filters for recipes by category tag (one per supported prefix)
/// e.g., category = "italian" -> #t = "nostrcooking-italian" and #t = "zapcooking-italian"
pub fn recipes_by_tag_filters(tag: &str, limit: usize, until: Option<u64>) -> Vec<Filter> {
    let tag_slug = tag.to_lowercase().replace(' ', "-");
    RECIPE_TAG_PREFIXES
        .iter()
        .map(|prefix| {
            let hashtag = format!("{}-{}", prefix, tag_slug);
            let mut filter = Filter::new()
                .kind(Kind::LongFormTextNote)
                .hashtag(&hashtag)
                .limit(limit);
            if let Some(ts) = until {
                filter = filter.until(Timestamp::from(ts));
            }
            filter
        })
        .collect()
}
/// Build filters for recipes by author (one per supported prefix)
pub fn recipes_by_author_filters(
    pubkey: PublicKey,
    limit: usize,
    until: Option<u64>,
) -> Vec<Filter> {
    RECIPE_TAG_PREFIXES
        .iter()
        .map(|prefix| {
            let mut filter = Filter::new()
                .kind(Kind::LongFormTextNote)
                .author(pubkey)
                .hashtag(*prefix)
                .limit(limit);
            if let Some(ts) = until {
                filter = filter.until(Timestamp::from(ts));
            }
            filter
        })
        .collect()
}
/// Build filters for recent recipes (for discover section, one per supported prefix)
pub fn recent_recipes_filters(limit: usize, until: Option<u64>) -> Vec<Filter> {
    RECIPE_TAG_PREFIXES
        .iter()
        .map(|prefix| {
            let mut filter = Filter::new()
                .kind(Kind::LongFormTextNote)
                .hashtag(*prefix)
                .limit(limit);
            if let Some(ts) = until {
                filter = filter.until(Timestamp::from(ts));
            }
            filter
        })
        .collect()
}
/// Helper to fetch events from multiple filters and deduplicate by event id
async fn fetch_with_multiple_filters(
    filters: Vec<Filter>,
    timeout: Duration,
) -> StdResult<Vec<NostrEvent>, String> {
    use std::collections::HashSet;
    let mut all_events = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut errors: Vec<String> = Vec::new();
    let results = futures::future::join_all(
        filters
            .into_iter()
            .map(|filter| crate::stores::nostr_client::fetch_events_db_merge(filter, timeout)),
    )
    .await;
    for result in results {
        match result {
            Ok(events) => {
                for event in events {
                    if seen_ids.insert(event.id) {
                        all_events.push(event);
                    }
                }
            }
            Err(e) => {
                log::warn!("Recipe fetch error: {}", e);
                errors.push(e);
            }
        }
    }
    if all_events.is_empty() && !errors.is_empty() {
        return Err(format!("All recipe fetches failed: {}", errors.join("; ")));
    }
    if !errors.is_empty() {
        log::warn!(
            "Partial recipe fetch failures ({}): {}",
            errors.len(),
            errors.join("; ")
        );
    }
    all_events.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(all_events)
}
/// Fetch all recipes with pagination
pub async fn fetch_recipes(
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedRecipe>, String> {
    let filters = recent_recipes_filters(limit, until);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await;
    match result {
        Ok(events) => {
            let mut recipes = dedup_recipe_events(&events);
            recipes.truncate(limit);
            cache_recipes(&recipes);
            log::info!("Fetched {} recipes", recipes.len());
            Ok(recipes)
        }
        Err(e) => {
            log::error!("Failed to fetch recipes: {}", e);
            Err(e)
        }
    }
}
/// Fetch recipes by tag/category with pagination
pub async fn fetch_recipes_by_tag(
    tag: &str,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedRecipe>, String> {
    let filters = recipes_by_tag_filters(tag, limit, until);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await;
    match result {
        Ok(events) => {
            let mut recipes = dedup_recipe_events(&events);
            recipes.truncate(limit);
            cache_recipes(&recipes);
            log::info!("Fetched {} recipes for tag '{}'", recipes.len(), tag);
            Ok(recipes)
        }
        Err(e) => {
            log::error!("Failed to fetch recipes by tag '{}': {}", tag, e);
            Err(e)
        }
    }
}
/// Fetch recipes by author (chef) with pagination
pub async fn fetch_recipes_by_author(
    pubkey_hex: &str,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedRecipe>, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filters = recipes_by_author_filters(pubkey, limit, until);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await;
    match result {
        Ok(events) => {
            let mut recipes = dedup_recipe_events(&events);
            recipes.truncate(limit);
            cache_recipes(&recipes);
            log::info!("Fetched {} recipes by author", recipes.len());
            Ok(recipes)
        }
        Err(e) => {
            log::error!("Failed to fetch recipes by author: {}", e);
            Err(e)
        }
    }
}
/// Fetch a specific recipe by naddr
pub async fn fetch_recipe_by_naddr(naddr: &str) -> StdResult<Option<CachedRecipe>, String> {
    if let Some(cached) = get_cached_recipe_by_naddr(naddr) {
        return Ok(Some(cached));
    }
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    let event = crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
        parsed.kind,
        parsed.pubkey,
        parsed.identifier,
        parsed.relay_hints,
    )
    .await?;
    if let Some(event) = event
        && let Some(recipe) = parse_recipe_event(&event) {
            cache_recipe(recipe.clone());
            return Ok(Some(recipe));
        }
    Ok(None)
}
/// Search recipes by title, summary, or content
/// Supports tag aliases (e.g., searching "bbq" matches "Barbecue")
pub async fn search_recipes(query: &str, limit: usize) -> StdResult<Vec<CachedRecipe>, String> {
    let query_lower = query.to_lowercase();
    let normalized_query = crate::utils::recipe_tags::normalize_tag(query);
    let normalized_lower = normalized_query.to_lowercase();
    let recipes = fetch_recipes(500, None).await?;
    let matching_recipes: Vec<CachedRecipe> = recipes
        .into_iter()
        .filter(|r| {
            if r.metadata.title.to_lowercase().contains(&query_lower) {
                return true;
            }
            if let Some(ref summary) = r.metadata.summary
                && summary.to_lowercase().contains(&query_lower) {
                    return true;
                }
            for tag in &r.metadata.tags {
                let tag_lower = tag.to_lowercase();
                if tag_lower.contains(&query_lower) {
                    return true;
                }
                if normalized_lower != query_lower && tag_lower.contains(&normalized_lower) {
                    return true;
                }
            }
            r.event.content.to_lowercase().contains(&query_lower)
        })
        .take(limit)
        .collect();
    log::info!(
        "Search '{}' found {} recipes (normalized: '{}')",
        query,
        matching_recipes.len(),
        normalized_query
    );
    Ok(matching_recipes)
}
/// Update an existing recipe (republish with same d-tag)
pub async fn update_recipe(
    original_slug: &str,
    title: &str,
    summary: Option<&str>,
    image_urls: &[String],
    content: &str,
    tags: Vec<String>,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut event_tags: Vec<Tag> = vec![
        Tag::identifier(original_slug),
        Tag::custom("title", vec![title]),
        Tag::hashtag(RECIPE_TAG_PREFIX),
        Tag::hashtag(RECIPE_TAG_PREFIX_ALT),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, original_slug)),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX_ALT, original_slug)),
        Tag::custom("published_at",
            vec![crate::platform::timestamp::now_secs().to_string()],
        ),
    ];
    if let Some(s) = summary {
        event_tags.push(Tag::custom("summary",
            vec![s.to_string()],
        ));
    }
    for img in image_urls {
        let trimmed = img.trim();
        if crate::utils::validation::is_valid_http_url(trimmed) {
            event_tags.push(Tag::custom("image", vec![trimmed.to_string()]));
        }
    }
    for tag in tags {
        let tag_slug = tag.to_lowercase().replace(' ', "-");
        event_tags.push(Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, tag_slug)));
        event_tags.push(Tag::hashtag(format!(
            "{}-{}",
            RECIPE_TAG_PREFIX_ALT, tag_slug
        )));
    }
    let builder = EventBuilder::new(Kind::LongFormTextNote, content).tags(event_tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    let _event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("recipe".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await?;
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()?;
    let naddr =
        crate::stores::nostr_client::make_naddr_with_hints(KIND_RECIPE, &pubkey, original_slug)
            .await?;
    Ok(naddr)
}
/// Tag with usage count
#[derive(Clone, Debug)]
pub struct TagWithCount {
    pub tag: String,
    pub count: usize,
}
/// Compute popular tags with counts
pub async fn compute_popular_tags(limit: usize) -> StdResult<Vec<TagWithCount>, String> {
    let filters = recipes_filters(500);
    let events = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await?;
    let mut tag_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let prefixes: Vec<String> = RECIPE_TAG_PREFIXES
        .iter()
        .map(|p| format!("{}-", p))
        .collect();
    for event in &events {
        if !is_recipe_event(event) {
            continue;
        }
        for tag in event.tags.iter() {
            if tag.kind() == "t"
                && let Some(content) = tag.content() {
                    let tag_name = prefixes
                        .iter()
                        .find_map(|prefix| content.strip_prefix(prefix.as_str()));
                    if let Some(tag_name) = tag_name {
                        let display_name = tag_name
                            .split('-')
                            .map(|s| {
                                let mut chars = s.chars();
                                match chars.next() {
                                    Some(c) => c.to_uppercase().chain(chars).collect(),
                                    None => String::new(),
                                }
                            })
                            .collect::<Vec<String>>()
                            .join(" ");
                        *tag_counts.entry(display_name).or_insert(0) += 1;
                    }
                }
        }
    }
    let mut tags: Vec<TagWithCount> = tag_counts
        .into_iter()
        .map(|(tag, count)| TagWithCount { tag, count })
        .collect();
    tags.sort_compact_by_key(|b| std::cmp::Reverse(b.count));
    tags.truncate(limit);
    log::info!("Computed {} popular tags", tags.len());
    Ok(tags)
}

/// Optional extra metadata attached to a published/updated recipe (Kitchen Soundtrack, Voice Tips, Source URL).
#[derive(Clone, Debug, Default)]
pub struct RecipePublishExtras {
    pub soundtrack_coord: Option<String>,
    pub voice_tip_ids: Vec<String>,
    pub source_url: Option<String>,
    /// Optional upstream recipe coordinate when forking (also adds 20%/80% NIP-57 zap split).
    pub forked_from: Option<(String, String)>,
}

/// Publish a new recipe with optional NBIP/NIP-A0 Kitchen Soundtrack, Voice Tips, Source URL, or Fork splits.
pub async fn publish_recipe_with_extras(
    title: &str,
    summary: Option<&str>,
    image_urls: &[String],
    content: &str,
    tags: Vec<String>,
    extras: RecipePublishExtras,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let slug = crate::utils::recipe_slug(title);
    let mut event_tags: Vec<Tag> = vec![
        Tag::identifier(&slug),
        Tag::custom("title", vec![title]),
        Tag::hashtag(RECIPE_TAG_PREFIX),
        Tag::hashtag(RECIPE_TAG_PREFIX_ALT),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, slug)),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX_ALT, slug)),
        Tag::custom(
            "published_at",
            vec![crate::platform::timestamp::now_secs().to_string()],
        ),
    ];
    if let Some(s) = summary
        && !s.trim().is_empty()
    {
        event_tags.push(Tag::custom("summary", vec![s.trim().to_string()]));
    }
    for img in image_urls {
        let trimmed = img.trim();
        if crate::utils::validation::is_valid_http_url(trimmed) {
            event_tags.push(Tag::custom("image", vec![trimmed.to_string()]));
        }
    }
    if let Some(ref sc) = extras.soundtrack_coord
        && !sc.trim().is_empty()
    {
        event_tags.push(Tag::custom(
            "a",
            vec![sc.trim().to_string(), String::new(), "soundtrack".to_string()],
        ));
    }
    for eid in &extras.voice_tip_ids {
        if !eid.trim().is_empty() {
            event_tags.push(Tag::custom(
                "e",
                vec![eid.trim().to_string(), String::new(), "voice-tip".to_string()],
            ));
        }
    }
    if let Some(ref src) = extras.source_url
        && crate::utils::validation::is_valid_http_url(src)
    {
        event_tags.push(Tag::custom("r", vec![src.trim().to_string()]));
    }
    if let Some((ref orig_coord, ref orig_pk)) = extras.forked_from {
        event_tags.push(Tag::custom("forked-from", vec![orig_coord.clone()]));
        if let Ok(pk) = PublicKey::parse(orig_pk) {
            event_tags.push(Tag::public_key(pk));
            if let Ok(my_pk) = crate::stores::nostr_client::get_cached_pubkey() {
                let my_hex = my_pk.to_hex();
                if my_hex != *orig_pk {
                    event_tags.push(Tag::custom("zap", vec![my_hex, String::new(), "80".to_string()]));
                    event_tags.push(Tag::custom(
                        "zap",
                        vec![orig_pk.clone(), String::new(), "20".to_string()],
                    ));
                }
            }
        }
    }
    for tag in tags {
        let tag_slug = tag.to_lowercase().replace(' ', "-");
        event_tags.push(Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, tag_slug)));
        event_tags.push(Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX_ALT, tag_slug)));
    }
    let builder = EventBuilder::new(Kind::LongFormTextNote, content).tags(event_tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("recipe".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await?;
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()?;
    crate::stores::nostr_client::make_naddr_with_hints(KIND_RECIPE, &pubkey, &slug).await
}

/// Reactive O(1) check whether a recipe `a_tag` is saved in the user's personal Keepers list.
pub fn is_kitchen_keeper_reactive(a_tag: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    KITCHEN_KEEPERS
        .read()
        .recipe_coords
        .iter()
        .any(|c| c == a_tag)
}

async fn ensure_kitchen_keepers_hydrated_locked(
    generation: u64,
) -> StdResult<nostrblue_protocol::recipes::cookbook_export::KitchenKeepers, String> {
    use nostrblue_protocol::recipes::cookbook_export::{KitchenKeepers, KITCHEN_KEEPERS_D_TAG};
    if KITCHEN_KEEPERS_HYDRATED_GEN.load(std::sync::atomic::Ordering::Acquire) == generation {
        return Ok(KITCHEN_KEEPERS.peek().clone());
    }
    let pubkey_hex = crate::stores::auth_store::get_pubkey()
        .ok_or_else(|| "Sign in to save Keepers.".to_string())?;
    let local_key = format!("nostrblue_kitchen_keepers_v1:{pubkey_hex}");
    let mut best = crate::platform::storage::get::<KitchenKeepers>(&local_key).unwrap_or_default();

    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Err("Signer is not attached yet.".to_string());
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(30078))
        .identifier(KITCHEN_KEEPERS_D_TAG)
        .limit(3);
    let events = crate::stores::nostr_client::fetch_private_outbox_events_verified(
        filter,
        "recipe_store::load_kitchen_keepers",
    )
    .await?;
    if !crate::stores::auth_store::session_current(generation) {
        return Err("Account session changed during Keepers sync.".to_string());
    }
    if let Some(newest) = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        let signer = crate::stores::signer::get_signer()
            .ok_or("Signer not initialized")?
            .as_nostr_signer();
        let json = signer
            .nip44_decrypt(&pk, &newest.content)
            .await
            .map_err(|e| format!("Failed to decrypt Recipe Keepers: {e}"))?;
        let remote = serde_json::from_str::<KitchenKeepers>(&json)
            .map_err(|e| format!("Failed to parse Recipe Keepers: {e}"))?;
        if !crate::stores::auth_store::session_current(generation) {
            return Err("Account session changed during Keepers sync.".to_string());
        }
        if remote.updated_at >= best.updated_at {
            best = remote;
            let _ = crate::platform::storage::set(&local_key, &best);
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *KITCHEN_KEEPERS.write() = best.clone();
        *KITCHEN_KEEPERS_HYDRATED.write() = true;
    }
    KITCHEN_KEEPERS_HYDRATED_GEN.store(generation, std::sync::atomic::Ordering::Release);
    Ok(best)
}

/// Load the user's encrypted Recipe Keepers (`kind 30078`, `d = "nostr.blue/kitchen-keepers"`).
pub async fn load_kitchen_keepers() -> nostrblue_protocol::recipes::cookbook_export::KitchenKeepers {
    let generation = crate::stores::auth_store::session_generation();
    let _guard = KITCHEN_KEEPERS_LOCK.lock().await;
    match ensure_kitchen_keepers_hydrated_locked(generation).await {
        Ok(keepers) => keepers,
        Err(e) => {
            log::warn!("Recipe Keepers hydration failed (fail-closed): {e}");
            KITCHEN_KEEPERS.peek().clone()
        }
    }
}

/// Toggle a recipe `a_tag` in the user's encrypted Recipe Keepers list.
pub async fn toggle_kitchen_keeper(a_tag: &str) -> StdResult<bool, String> {
    use nostrblue_protocol::recipes::cookbook_export::KITCHEN_KEEPERS_D_TAG;
    let generation = crate::stores::auth_store::session_generation();
    let _guard = KITCHEN_KEEPERS_LOCK.lock().await;
    let mut keepers = ensure_kitchen_keepers_hydrated_locked(generation).await?;
    if keepers.is_read_only_future_schema() {
        return Err("Recipe Keepers use a newer schema version (read-only).".to_string());
    }
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return Err("Sign in to save Keepers.".to_string());
    };
    let now_saved = if let Some(pos) = keepers.recipe_coords.iter().position(|c| c == a_tag) {
        keepers.recipe_coords.remove(pos);
        false
    } else {
        keepers.recipe_coords.insert(0, a_tag.to_string());
        true
    };
    keepers.updated_at = crate::platform::timestamp::now_secs();
    if !crate::stores::auth_store::session_current(generation) {
        return Err("Account session changed before saving Keepers.".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *KITCHEN_KEEPERS.write() = keepers.clone();
    }
    let local_key = format!("nostrblue_kitchen_keepers_v1:{pubkey_hex}");
    let _ = crate::platform::storage::set(&local_key, &keepers);

    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Ok(now_saved);
    }
    let pk = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let json = serde_json::to_string(&keepers).map_err(|e| format!("Serialize error: {e}"))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Signer not initialized")?
        .as_nostr_signer();
    let ciphertext = signer
        .nip44_encrypt(&pk, &json)
        .await
        .map_err(|e| format!("Encrypt error: {e}"))?;
    if !crate::stores::auth_store::session_current(generation) {
        return Err("Account session changed before publishing Keepers.".to_string());
    }
    let builder = EventBuilder::new(Kind::Custom(30078), ciphertext).tags([
        Tag::identifier(KITCHEN_KEEPERS_D_TAG),
        Tag::custom("alt", vec!["Encrypted recipe keepers".to_string()]),
    ]);
    let outbox = crate::stores::relay::nip65::OUTBOX_RELAYS.peek().clone();
    if !outbox.is_empty() {
        crate::stores::publish_queue::enqueue_builder_targeted(
            builder,
            QueueEventType::Other("keepers".to_string()),
            outbox,
        )
        .await?;
    } else {
        crate::stores::publish_queue::enqueue_builder(
            builder,
            QueueEventType::Other("keepers".to_string()),
        )
        .await?;
    }
    Ok(now_saved)
}

/// Fetch community "I Made This!" (PlatedBy) notes referencing a recipe coordinate.
pub async fn fetch_plated_notes(recipe_a_tag: &str, limit: usize) -> StdResult<Vec<NostrEvent>, String> {
    let filter = Filter::new()
        .kind(Kind::TextNote)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), recipe_a_tag)
        .limit(limit);
    let mut events =
        crate::stores::nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await?;
    events.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    Ok(events)
}

/// Publish an "I Made This!" PlatedBy note referencing a recipe coordinate (with optional photo URL).
pub async fn publish_plated_note(
    recipe: &CachedRecipe,
    note: &str,
    photo_url: Option<&str>,
) -> StdResult<String, String> {
    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to share your plate.".to_string());
    }
    let d_tag = recipe
        .metadata
        .identifier
        .as_deref()
        .ok_or("Recipe has no identifier")?;
    let coord = Coordinate::new(Kind::LongFormTextNote, recipe.event.pubkey).identifier(d_tag);
    let mut tags = vec![
        Tag::coordinate(coord, None),
        Tag::public_key(recipe.event.pubkey),
        Tag::hashtag("plated"),
        Tag::hashtag(RECIPE_TAG_PREFIX),
    ];
    let mut content = if note.trim().is_empty() {
        format!("I made {}! #plated #nostrcooking", recipe.metadata.title)
    } else {
        note.trim().to_string()
    };
    if let Some(url) = photo_url.filter(|u| crate::utils::validation::is_valid_http_url(u)) {
        if !content.contains(url) {
            content.push_str(&format!("\n\n{url}"));
        }
        tags.push(Tag::custom("imeta", vec![format!("url {url}")]));
    }
    let builder = EventBuilder::new(Kind::TextNote, content).tags(tags);
    let ev = crate::stores::publish_queue::enqueue_builder(builder, QueueEventType::Note).await?;
    Ok(ev.id.to_hex())
}

/// Fetch short-form cooking video **Bites** (`kind 22` / `34236`) tagged with recipe hashtags.
pub async fn fetch_recipe_bites(limit: usize) -> StdResult<Vec<NostrEvent>, String> {
    use nostrblue_protocol::recipes::cookbook_export::{is_recipe_bite_event, RECIPE_BITE_HASHTAGS};
    let filter = Filter::new()
        .kinds([Kind::Custom(22), Kind::Custom(34236)])
        .hashtags(RECIPE_BITE_HASHTAGS.iter().copied())
        .limit(limit.saturating_mul(2).max(limit));
    let mut events = fetch_with_multiple_filters(vec![filter], Duration::from_secs(6)).await?;
    events.retain(is_recipe_bite_event);
    events.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    events.truncate(limit);
    Ok(events)
}

/// Fetch NIP-A0 Voice Kitchen Tips (`kind 1244` / `1222`) attached to or referencing a recipe.
pub async fn fetch_voice_kitchen_tips(recipe: &CachedRecipe) -> StdResult<Vec<NostrEvent>, String> {
    let mut filters = vec![
        Filter::new()
            .kinds([Kind::Custom(1244), Kind::Custom(1222)])
            .custom_tag(SingleLetterTag::from_char('A').unwrap(), &recipe.a_tag)
            .limit(30),
        Filter::new()
            .kinds([Kind::Custom(1244), Kind::Custom(1222)])
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), &recipe.a_tag)
            .limit(30),
    ];
    let explicit_ids: Vec<EventId> = recipe
        .metadata
        .voice_tip_ids
        .iter()
        .filter_map(|hex| EventId::from_hex(hex).ok())
        .collect();
    if !explicit_ids.is_empty() {
        filters.push(Filter::new().ids(explicit_ids));
    }
    let mut events = fetch_with_multiple_filters(filters, Duration::from_secs(6)).await?;
    events.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    Ok(events)
}

/// Publish a NIP-A0 Voice Kitchen Tip (`kind 1244`) on a recipe with an uploaded audio URL.
pub async fn publish_voice_kitchen_tip(
    recipe: &CachedRecipe,
    audio_url: &str,
    caption: &str,
    duration_secs: Option<u32>,
) -> StdResult<String, String> {
    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to share a voice tip.".to_string());
    }
    if !crate::utils::validation::is_valid_http_url(audio_url) {
        return Err("Please upload or provide a valid audio URL.".to_string());
    }
    let author_hex = recipe.event.pubkey.to_hex();
    let mut imeta_parts = vec![format!("url {}", audio_url.trim())];
    if let Some(dur) = duration_secs {
        imeta_parts.push(format!("duration {dur}"));
    }
    let mut tags = vec![
        Tag::custom("A", vec![recipe.a_tag.clone()]),
        Tag::custom("K", vec![KIND_RECIPE.to_string()]),
        Tag::custom("P", vec![author_hex.clone()]),
        Tag::custom("a", vec![recipe.a_tag.clone()]),
        Tag::custom("k", vec![KIND_RECIPE.to_string()]),
        Tag::custom("p", vec![author_hex]),
        Tag::custom("imeta", imeta_parts),
        Tag::hashtag("voice-tip"),
        Tag::hashtag(RECIPE_TAG_PREFIX),
    ];
    if !caption.trim().is_empty() {
        tags.push(Tag::custom("alt", vec![caption.trim().to_string()]));
    }
    let builder = EventBuilder::new(Kind::Custom(1244), audio_url.trim()).tags(tags);
    let ev = crate::stores::publish_queue::enqueue_builder(
        builder,
        QueueEventType::Other("voice-tip".to_string()),
    )
    .await?;
    Ok(ev.id.to_hex())
}
