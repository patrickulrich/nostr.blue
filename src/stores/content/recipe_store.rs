//! Recipe Store
//! Handles Kind 30023 recipes with `nostrcooking` tag - caching, filtering, and publishing
//!
//! Recipe store for Kind 30023 recipe events
#![allow(dead_code)]
use dioxus::prelude::*;
use lru::LruCache;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};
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
const CHEF_CACHE_SIZE: usize = 50;
/// A cached recipe with both parsed content and metadata
#[derive(Clone, Debug, PartialEq)]
pub struct CachedRecipe {
    pub event: NostrEvent,
    pub metadata: RecipeMetadata,
    pub parsed: Option<ParsedRecipe>,
    pub naddr: String,
    pub a_tag: String,
}
/// Recipe engagement stats
#[derive(Clone, Debug, Default)]
pub struct RecipeEngagement {
    pub likes: usize,
    pub comments: usize,
    pub zaps_total_msats: u64,
}
/// Popular chef data
#[derive(Clone, Debug)]
pub struct PopularChef {
    pub pubkey: String,
    pub recipe_count: usize,
}
/// Recipe cache (keyed by a_tag: "30023:pubkey:d_tag")
pub static RECIPES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, CachedRecipe>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(RECIPE_CACHE_SIZE).unwrap())));
/// Popular chefs cache
pub static POPULAR_CHEFS: GlobalSignal<Vec<PopularChef>> = GlobalSignal::new(Vec::new);
/// Trending recipes cache (recent recipes with high engagement)
pub static TRENDING_RECIPES: GlobalSignal<Vec<CachedRecipe>> = GlobalSignal::new(Vec::new);
/// Loading states
pub static LOADING_RECIPES: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_CHEFS: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Store initialization flag
pub static RECIPE_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Active user's encrypted Recipe Keepers (`kind 30078`, `d = "nostr.blue/kitchen-keepers"`).
pub static KITCHEN_KEEPERS: GlobalSignal<nostrblue_protocol::recipes::cookbook_export::KitchenKeepers> =
    GlobalSignal::new(nostrblue_protocol::recipes::cookbook_export::KitchenKeepers::default);
/// Get a recipe from cache by a_tag
pub fn get_cached_recipe(a_tag: &str) -> Option<CachedRecipe> {
    RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(a_tag).cloned()
}
/// Get a recipe from cache by naddr
pub fn get_cached_recipe_by_naddr(naddr: &str) -> Option<CachedRecipe> {
    let cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, r)| r.naddr == naddr)
        .map(|(_, r)| r.clone())
}
/// Cache a recipe
pub fn cache_recipe(recipe: CachedRecipe) {
    RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(recipe.a_tag.clone(), recipe);
}
/// Cache multiple recipes
pub fn cache_recipes(recipes: &[CachedRecipe]) {
    let mut cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for recipe in recipes {
        cache.put(recipe.a_tag.clone(), recipe.clone());
    }
}
/// Get all cached recipes
pub fn get_all_cached_recipes() -> Vec<CachedRecipe> {
    let cache = RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, r)| r.clone()).collect()
}
/// Clear recipe cache
pub fn clear_cache() {
    RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if dioxus::core::Runtime::try_current().is_some() {
        *TRENDING_RECIPES.write() = Vec::new();
        *POPULAR_CHEFS.write() = Vec::new();
        *RECIPE_STORE_INITIALIZED.write() = false;
        *KITCHEN_KEEPERS.write() =
            nostrblue_protocol::recipes::cookbook_export::KitchenKeepers::default();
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
/// Build filter for a specific recipe by coordinate
pub fn recipe_by_coord_filter(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::LongFormTextNote)
        .author(pubkey)
        .identifier(identifier)
}
/// Build filter for recipe reactions (kind 7)
pub fn recipe_reactions_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Reaction)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}
/// Build filter for recipe comments (kind 1)
pub fn recipe_comments_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::TextNote)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}
/// Build filter for recipe zaps (kind 9735)
pub fn recipe_zaps_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::ZapReceipt)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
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
    all_events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(all_events)
}
/// Fetch all recipes with pagination
pub async fn fetch_recipes(
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedRecipe>, String> {
    *LOADING_RECIPES.write() = true;
    let filters = recent_recipes_filters(limit, until);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await;
    *LOADING_RECIPES.write() = false;
    match result {
        Ok(events) => {
            let mut recipes: Vec<CachedRecipe> =
                events.iter().filter_map(parse_recipe_event).collect();
            recipes.sort_by_key(|b| std::cmp::Reverse(b.event.created_at));
            recipes.truncate(limit);
            cache_recipes(&recipes);
            *RECIPE_STORE_INITIALIZED.write() = true;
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
    *LOADING_RECIPES.write() = true;
    let filters = recipes_by_tag_filters(tag, limit, until);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await;
    *LOADING_RECIPES.write() = false;
    match result {
        Ok(events) => {
            let mut recipes: Vec<CachedRecipe> =
                events.iter().filter_map(parse_recipe_event).collect();
            recipes.sort_by_key(|b| std::cmp::Reverse(b.event.created_at));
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
    *LOADING_RECIPES.write() = true;
    let filters = recipes_by_author_filters(pubkey, limit, until);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(15)).await;
    *LOADING_RECIPES.write() = false;
    match result {
        Ok(events) => {
            let mut recipes: Vec<CachedRecipe> =
                events.iter().filter_map(parse_recipe_event).collect();
            recipes.sort_by_key(|b| std::cmp::Reverse(b.event.created_at));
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
/// Fetch recipe engagement stats
pub async fn fetch_recipe_engagement(a_tag: &str) -> StdResult<RecipeEngagement, String> {
    let reactions_filter = recipe_reactions_filter(a_tag, 500);
    let comments_filter = recipe_comments_filter(a_tag, 200);
    let zaps_filter = recipe_zaps_filter(a_tag, 100);
    let (reactions_result, comments_result, zaps_result) = futures::join!(
        crate::stores::nostr_client::fetch_events_db_merge(
            reactions_filter,
            Duration::from_secs(5)
        ),
        crate::stores::nostr_client::fetch_events_db_merge(
            comments_filter,
            Duration::from_secs(5)
        ),
        crate::stores::nostr_client::fetch_events_db_merge(zaps_filter, Duration::from_secs(5)),
    );
    let likes = reactions_result
        .map(|events| {
            events
                .iter()
                .filter(|e| {
                    let content = &e.content;
                    content.is_empty()
                        || content == "+"
                        || content == "like"
                        || content
                            .chars()
                            .next()
                            .map(|c| !c.is_ascii() || c == '+')
                            .unwrap_or(true)
                })
                .count()
        })
        .unwrap_or(0);
    let comments = comments_result.map(|events| events.len()).unwrap_or(0);
    // Resolve allowed recipients (`{ recipe_author } ∪ zap splits`) and prime
    // ONLY those provider keys before verifying receipts.
    let client_opt = crate::stores::nostr_client::get_client();
    let allowed = crate::services::aggregation::resolve_coordinate_zap_recipients(
        client_opt.as_ref(),
        a_tag,
    )
    .await;
    if zaps_result.is_ok() {
        crate::services::aggregation::prime_zap_recipient_pubkeys(&allowed).await;
    }
    // A receipt is remote input: only a verified one bound to BOTH `a_tag`
    // and its legitimate recipe recipients counts.
    let zaps_total_msats = zaps_result
        .map(|events| {
            events
                .iter()
                .filter_map(|ev| {
                    crate::services::aggregation::verified_zap_for_coordinate_recipients(
                        ev,
                        Some(a_tag),
                        Some(&allowed),
                    )
                })
                .map(|(zap, _)| zap.amount_msats)
                .sum::<u64>()
        })
        .unwrap_or(0);
    Ok(RecipeEngagement {
        likes,
        comments,
        zaps_total_msats,
    })
}
/// Fetch popular chefs (authors with most recipes)
pub async fn fetch_popular_chefs(limit: usize) -> StdResult<Vec<PopularChef>, String> {
    *LOADING_CHEFS.write() = true;
    let filters = recipes_filters(500);
    let result = fetch_with_multiple_filters(filters, Duration::from_secs(20)).await;
    *LOADING_CHEFS.write() = false;
    match result {
        Ok(events) => {
            let mut author_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for event in &events {
                if is_recipe_event(event) {
                    let pubkey = event.pubkey.to_hex();
                    *author_counts.entry(pubkey).or_insert(0) += 1;
                }
            }
            let mut chefs: Vec<PopularChef> = author_counts
                .into_iter()
                .map(|(pubkey, recipe_count)| PopularChef {
                    pubkey,
                    recipe_count,
                })
                .collect();
            chefs.sort_by_key(|b| std::cmp::Reverse(b.recipe_count));
            chefs.truncate(limit);
            *POPULAR_CHEFS.write() = chefs.clone();
            log::info!("Fetched {} popular chefs", chefs.len());
            Ok(chefs)
        }
        Err(e) => {
            log::error!("Failed to fetch popular chefs: {}", e);
            Err(e)
        }
    }
}
/// Fetch trending/discover recipes (recent with validation)
pub async fn fetch_discover_recipes(limit: usize) -> StdResult<Vec<CachedRecipe>, String> {
    let recipes = fetch_recipes(limit * 2, None).await?;
    let valid_recipes: Vec<CachedRecipe> = recipes
        .into_iter()
        .filter(|r| r.parsed.is_some())
        .take(limit)
        .collect();
    *TRENDING_RECIPES.write() = valid_recipes.clone();
    Ok(valid_recipes)
}
/// Fetch trending recipes (recent valid recipes with images)
/// Prioritizes recipes with images and valid parsed content
pub async fn fetch_trending_recipes(limit: usize) -> StdResult<Vec<CachedRecipe>, String> {
    let recipes = fetch_recipes(limit * 3, None).await?;
    let mut valid_recipes: Vec<CachedRecipe> =
        recipes.into_iter().filter(|r| r.parsed.is_some()).collect();
    valid_recipes.sort_by(|a, b| {
        let a_has_image = !a.metadata.images.is_empty();
        let b_has_image = !b.metadata.images.is_empty();
        match (a_has_image, b_has_image) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => b.event.created_at.cmp(&a.event.created_at),
        }
    });
    valid_recipes.truncate(limit);
    *TRENDING_RECIPES.write() = valid_recipes.clone();
    Ok(valid_recipes)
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
/// Publish a new recipe
pub async fn publish_recipe(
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
    let slug = crate::utils::recipe_slug(title);
    let mut event_tags: Vec<Tag> = vec![
        Tag::identifier(&slug),
        Tag::custom("title", vec![title]),
        Tag::hashtag(RECIPE_TAG_PREFIX),
        Tag::hashtag(RECIPE_TAG_PREFIX_ALT),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, slug)),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX_ALT, slug)),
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
        if let Ok(url) = Url::parse(img) {
            event_tags.push(Tag::custom("image", vec![url.to_string()]));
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
        crate::stores::nostr_client::make_naddr_with_hints(KIND_RECIPE, &pubkey, &slug).await?;
    Ok(naddr)
}
/// Fork (copy) an existing recipe for editing
pub async fn fork_recipe(
    original: &CachedRecipe,
    new_title: &str,
    new_content: &str,
    new_tags: Vec<String>,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let slug = crate::utils::recipe_slug(new_title);
    let mut event_tags: Vec<Tag> = vec![
        Tag::identifier(&slug),
        Tag::custom("title", vec![new_title]),
        Tag::hashtag(RECIPE_TAG_PREFIX),
        Tag::hashtag(RECIPE_TAG_PREFIX_ALT),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, slug)),
        Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX_ALT, slug)),
        Tag::custom("published_at",
            vec![crate::platform::timestamp::now_secs().to_string()],
        ),
        Tag::custom("forked-from",
            vec![original.a_tag.clone()],
        ),
        Tag::public_key(original.event.pubkey),
    ];
    for img in &original.metadata.images {
        if let Ok(url) = Url::parse(img) {
            event_tags.push(Tag::custom("image", vec![url.to_string()]));
        }
    }
    for tag in new_tags {
        let tag_slug = tag.to_lowercase().replace(' ', "-");
        event_tags.push(Tag::hashtag(format!("{}-{}", RECIPE_TAG_PREFIX, tag_slug)));
        event_tags.push(Tag::hashtag(format!(
            "{}-{}",
            RECIPE_TAG_PREFIX_ALT, tag_slug
        )));
    }
    let builder = EventBuilder::new(Kind::LongFormTextNote, new_content).tags(event_tags);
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
        crate::stores::nostr_client::make_naddr_with_hints(KIND_RECIPE, &pubkey, &slug).await?;
    Ok(naddr)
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
        if let Ok(url) = Url::parse(img) {
            event_tags.push(Tag::custom("image", vec![url.to_string()]));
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
/// Delete a recipe (publish deletion event)
pub async fn delete_recipe(recipe: &CachedRecipe) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if recipe.event.pubkey.to_hex() != current_pubkey {
        return Err("You can only delete your own recipes".to_string());
    }
    let coord = Coordinate::new(Kind::LongFormTextNote, recipe.event.pubkey)
        .identifier(recipe.metadata.identifier.as_deref().unwrap_or(""));
    let deletion_request = EventDeletionRequest::new().coordinate(coord);
    let builder = deletion_request.into_event_builder();
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("recipe".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    RECIPES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).pop(&recipe.a_tag);
    Ok(event_id)
}
/// Post a comment on a recipe
pub async fn comment_on_recipe(recipe: &CachedRecipe, content: &str) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let d_tag = recipe
        .metadata
        .identifier
        .as_deref()
        .ok_or("Recipe has no identifier")?;
    let coord = Coordinate::new(Kind::LongFormTextNote, recipe.event.pubkey).identifier(d_tag);
    let tags: Vec<Tag> = vec![
        Tag::coordinate(coord, None),
        Tag::public_key(recipe.event.pubkey),
    ];
    let builder = EventBuilder::new(Kind::TextNote, content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("recipe".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    Ok(event_id)
}
/// Recipe bookmark list kind (NIP-51): a curation set holding `a` tags
/// that name recipes.
pub const KIND_BOOKMARK_LIST: u16 = 30001;
/// The `d` tag of the recipe bookmark set.
const RECIPE_BOOKMARKS_D_TAG: &str = "recipes";

/// The recipe bookmarks a set's tags hold: its `a` entries naming a recipe.
fn recipe_bookmarks_from_tags<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> Vec<String> {
    tags.into_iter()
        .filter(|tag| tag.kind() == "a")
        .filter_map(|tag| tag.content())
        .filter(|a_tag| a_tag.starts_with(&format!("{}:", KIND_RECIPE)))
        .map(str::to_string)
        .collect()
}

/// Fetch a user's recipe bookmarks
pub async fn fetch_recipe_bookmarks(user_pubkey: &str) -> StdResult<Vec<String>, String> {
    let pubkey = PublicKey::from_hex(user_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_BOOKMARK_LIST))
        .author(pubkey)
        .hashtag(RECIPE_TAG_PREFIX)
        .limit(1);
    let events =
        crate::stores::nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5))
            .await?;
    // A replaceable event: when relays disagree, the newest version wins.
    Ok(events
        .into_iter()
        .max_by_key(|event| event.created_at)
        .map(|event| recipe_bookmarks_from_tags(event.tags.iter()))
        .unwrap_or_default())
}

/// The change to the set that bookmarks `a_tag`. The set's `t` tag comes
/// with its first bookmark.
fn add_recipe_bookmark(a_tag: &str) -> ListMutation {
    ListMutation::add(Tag::custom("a", [a_tag.to_string()])).and_add_tag_unless(
        Tag::hashtag(RECIPE_TAG_PREFIX),
        |tag| tag.kind() == "t" && tag.content() == Some(RECIPE_TAG_PREFIX),
    )
}

/// The change that removes the bookmark: the entries naming `a_tag`, and
/// nothing else.
fn remove_recipe_bookmark(a_tag: &str) -> ListMutation {
    let a_tag = a_tag.to_string();
    ListMutation::remove_where(move |tag| {
        tag.kind() == "a" && tag.content() == Some(a_tag.as_str())
    })
}

/// Toggle a recipe bookmark. The change is a delta on the set's newest
/// verified version, so whatever else the set holds — another kind of
/// bookmark, a tag this client does not write — stays. Returns whether the
/// recipe is bookmarked now, as the published set has it.
pub async fn toggle_recipe_bookmark(recipe: &CachedRecipe) -> StdResult<bool, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let bookmarked = fetch_recipe_bookmarks(&current_pubkey)
        .await?
        .contains(&recipe.a_tag);
    let mutation = if bookmarked {
        remove_recipe_bookmark(&recipe.a_tag)
    } else {
        add_recipe_bookmark(&recipe.a_tag)
    };
    let published = publish_verified_replaceable(
        Kind::Custom(KIND_BOOKMARK_LIST),
        Some(RECIPE_BOOKMARKS_D_TAG.to_string()),
        mutation,
        QueueEventType::Other("recipe".to_string()),
    )
    .await
    .map_err(|e| e.to_string())?;
    let now = recipe_bookmarks_from_tags(published.tags.iter()).contains(&recipe.a_tag);
    log::info!("Bookmark toggled for {}: {}", recipe.a_tag, now);
    Ok(now)
}
/// Check if recipe is bookmarked
pub async fn is_recipe_bookmarked(
    recipe: &CachedRecipe,
    user_pubkey: &str,
) -> StdResult<bool, String> {
    let bookmarks = fetch_recipe_bookmarks(user_pubkey).await?;
    Ok(bookmarks.contains(&recipe.a_tag))
}
/// Get recipe coordinate string
pub fn get_recipe_coordinate(recipe: &CachedRecipe) -> String {
    recipe.a_tag.clone()
}
/// Get recipe naddr for sharing
pub fn get_recipe_naddr(recipe: &CachedRecipe) -> String {
    recipe.naddr.clone()
}
/// Get shareable URL for a recipe
pub fn get_recipe_url(recipe: &CachedRecipe) -> String {
    format!("/recipes/{}", recipe.naddr)
}
/// Tag with usage count
#[derive(Clone, Debug)]
pub struct TagWithCount {
    pub tag: String,
    pub count: usize,
}
/// Collection for the explore page
#[derive(Clone, Debug)]
pub struct Collection {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub tag: String,
    pub image_url: Option<String>,
}
/// Static collection definitions
pub const STATIC_COLLECTIONS: &[(&str, &str, &str, &str)] = &[
    ("breakfast", "Breakfast Favorites", "Recipes", "Breakfast"),
    ("dessert", "Sweet Treats", "Recipes", "Dessert"),
    ("quick", "Quick & Easy", "Recipes", "Quick"),
    ("italian", "Italian Classics", "Recipes", "Italian"),
    ("healthy", "Healthy Choices", "Recipes", "Healthy"),
];
/// Fetch a sample recipe image for a collection tag
pub async fn fetch_collection_image(tag: &str) -> StdResult<Option<String>, String> {
    let filters = recipes_by_tag_filters(tag, 5, None);
    let events = fetch_with_multiple_filters(filters, Duration::from_secs(3)).await?;
    for event in events {
        if let Some(recipe) = parse_recipe_event(&event)
            && let Some(img) = recipe.metadata.primary_image() {
                return Ok(Some(img.clone()));
            }
    }
    Ok(None)
}
/// Fetch collections with images
pub async fn fetch_collections_with_images() -> Vec<Collection> {
    let mut collections = Vec::new();
    for (id, title, subtitle, tag) in STATIC_COLLECTIONS {
        let image_url = fetch_collection_image(tag).await.ok().flatten();
        collections.push(Collection {
            id: id.to_string(),
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            tag: tag.to_string(),
            image_url,
        });
    }
    collections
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
    tags.sort_by_key(|b| std::cmp::Reverse(b.count));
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
        if let Ok(url) = Url::parse(img) {
            event_tags.push(Tag::custom("image", vec![url.to_string()]));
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

/// Load the user's encrypted Recipe Keepers (`kind 30078`, `d = "nostr.blue/kitchen-keepers"`).
pub async fn load_kitchen_keepers() -> nostrblue_protocol::recipes::cookbook_export::KitchenKeepers {
    use nostrblue_protocol::recipes::cookbook_export::{KitchenKeepers, KITCHEN_KEEPERS_D_TAG};
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return KitchenKeepers::default();
    };
    let local_key = format!("nostrblue_kitchen_keepers_v1:{pubkey_hex}");
    let mut best = crate::platform::storage::get::<KitchenKeepers>(&local_key).unwrap_or_default();

    if *crate::stores::nostr_client::HAS_SIGNER.peek()
        && let Ok(pk) = PublicKey::parse(&pubkey_hex)
    {
        let filter = Filter::new()
            .author(pk)
            .kind(Kind::Custom(30078))
            .identifier(KITCHEN_KEEPERS_D_TAG)
            .limit(3);
        if let Ok(events) =
            crate::stores::nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await
            && let Some(newest) = events
                .iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            && let Some(signer) = crate::stores::signer::get_signer()
            && let Ok(json) = signer.as_nostr_signer().nip44_decrypt(&pk, &newest.content).await
            && let Ok(remote) = serde_json::from_str::<KitchenKeepers>(&json)
            && remote.updated_at >= best.updated_at
        {
            best = remote;
            let _ = crate::platform::storage::set(&local_key, &best);
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *KITCHEN_KEEPERS.write() = best.clone();
    }
    best
}

/// Toggle a recipe `a_tag` in the user's encrypted Recipe Keepers list.
pub async fn toggle_kitchen_keeper(a_tag: &str) -> StdResult<bool, String> {
    use nostrblue_protocol::recipes::cookbook_export::KITCHEN_KEEPERS_D_TAG;
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return Err("Sign in to save Keepers.".to_string());
    };
    let mut keepers = KITCHEN_KEEPERS.peek().clone();
    let now_saved = if let Some(pos) = keepers.recipe_coords.iter().position(|c| c == a_tag) {
        keepers.recipe_coords.remove(pos);
        false
    } else {
        keepers.recipe_coords.insert(0, a_tag.to_string());
        true
    };
    keepers.updated_at = crate::platform::timestamp::now_secs();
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
    events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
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
    let mut filters = Vec::new();
    for tag in RECIPE_BITE_HASHTAGS.iter().take(4) {
        filters.push(
            Filter::new()
                .kinds([Kind::Custom(22), Kind::Custom(34236)])
                .hashtag(*tag)
                .limit(limit),
        );
    }
    let mut events = fetch_with_multiple_filters(filters, Duration::from_secs(6)).await?;
    events.retain(is_recipe_bite_event);
    events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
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
    events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

    const RECIPE: &str = "30023:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:a-recipe";
    const OTHER: &str = "30023:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:another";

    fn slices(tags: &[Tag]) -> Vec<Vec<String>> {
        tags.iter()
            .map(|tag| tag.as_slice().iter().map(|s| s.to_string()).collect())
            .collect()
    }

    fn event(tags: &[Tag]) -> NostrEvent {
        EventBuilder::new(Kind::Custom(KIND_BOOKMARK_LIST), "")
            .tags(tags.to_vec())
            .finalize(&Keys::generate())
            .unwrap()
    }

    /// A toggle is one bookmark's worth of a delta. The toggle used to
    /// rebuild the set from the recipe bookmarks it had read, which dropped
    /// every other entry the set held.
    #[test]
    fn a_toggle_is_one_bookmark_of_a_delta() {
        let base = event(&[
            Tag::identifier(RECIPE_BOOKMARKS_D_TAG),
            Tag::hashtag(RECIPE_TAG_PREFIX),
            Tag::custom("a", ["30004:aa:not-a-recipe".to_string()]),
            Tag::custom("a", [RECIPE.to_string()]),
            Tag::custom("x", ["not-read-by-this-client".to_string()]),
        ]);
        let removed = preview_mutation(
            Some(&base),
            &remove_recipe_bookmark(RECIPE),
            Some(RECIPE_BOOKMARKS_D_TAG),
        );
        assert_eq!(
            slices(&removed),
            vec![
                vec!["d".to_string(), RECIPE_BOOKMARKS_D_TAG.to_string()],
                vec!["t".to_string(), RECIPE_TAG_PREFIX.to_string()],
                vec!["a".to_string(), "30004:aa:not-a-recipe".to_string()],
                vec!["x".to_string(), "not-read-by-this-client".to_string()],
            ]
        );

        let added = preview_mutation(
            Some(&event(&removed)),
            &add_recipe_bookmark(OTHER),
            Some(RECIPE_BOOKMARKS_D_TAG),
        );
        assert_eq!(recipe_bookmarks_from_tags(added.iter()), vec![OTHER.to_string()]);
        // One `t` tag, not two.
        assert_eq!(added.iter().filter(|tag| tag.kind() == "t").count(), 1);

        // The first bookmark creates the set, with its `t` tag.
        let first = preview_mutation(None, &add_recipe_bookmark(RECIPE), Some(RECIPE_BOOKMARKS_D_TAG));
        assert_eq!(
            slices(&first),
            vec![
                vec!["d".to_string(), RECIPE_BOOKMARKS_D_TAG.to_string()],
                vec!["a".to_string(), RECIPE.to_string()],
                vec!["t".to_string(), RECIPE_TAG_PREFIX.to_string()],
            ]
        );
        assert_eq!(recipe_bookmarks_from_tags(first.iter()), vec![RECIPE.to_string()]);
    }
}
