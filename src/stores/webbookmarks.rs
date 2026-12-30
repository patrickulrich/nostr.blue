use nostrblue_protocol::CompactSortExt;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use dioxus_stores::Store;
use nostr::event::Tag;
use nostr::prelude::{WebBookmark};
use nostr::prelude::{Event, Filter, IntoEventBuilder, Kind, PublicKey, Timestamp};
use std::time::Duration;
/// Global signal to track web bookmarks (kind 39701)
/// Store for web bookmarks with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct WebBookmarksStore {
    pub data: Vec<Event>,
}
pub static WEB_BOOKMARKS: dioxus_stores::GlobalStore<WebBookmarksStore> =
    Global::new(WebBookmarksStore::default);

/// Reset the bookmarks store (logout): the kind-39701 list is re-fetched for
/// the next account.
pub fn reset() {
    WEB_BOOKMARKS.resolve().data().write().clear();
}
/// Add a new web bookmark
///
/// # Arguments
/// * `url` - The URL (with or without https:// - will be stripped)
/// * `title` - Optional title
/// * `description` - Optional description (stored in .content)
/// * `image_url` - Optional image URL (stored in custom tag)
/// * `published_at` - Optional published timestamp
/// * `hashtags` - Optional list of hashtags/tags
pub async fn add_webbookmark(
    url: String,
    title: Option<String>,
    description: Option<String>,
    image_url: Option<String>,
    published_at: Option<u64>,
    hashtags: Vec<String>,
) -> Result<(), String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    // NIP-B0: the `d` tag omits the scheme ONLY for `https` — an `http://`
    // (or `gemini://`, `magnet:` …) URL keeps its scheme so readers can
    // reconstruct the exact resource and http/https bookmarks don't collide
    // under one coordinate. Stripping `http://` previously rewrote foreign
    // spec-correct bookmarks to a different `d` tag on favorite/archive
    // re-saves.
    let url_without_scheme = normalize_bookmark_url(&url);
    log::info!("Creating web bookmark for URL: {}", url_without_scheme);
    let mut bookmark =
        WebBookmark::new(description.unwrap_or_default(), url_without_scheme.clone());
    if let Some(t) = title {
        bookmark = bookmark.title(t);
    }
    if let Some(ts) = published_at {
        bookmark = bookmark.published_at(Timestamp::from(ts));
    }
    for tag in hashtags {
        bookmark = bookmark.hashtags(tag);
    }
    let mut builder = bookmark.into_event_builder();
    if let Some(img) = image_url
        && crate::utils::validation::is_valid_http_url(&img)
    {
        builder = builder.tag(Tag::custom("image", vec![img]));
    }
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("webbookmark".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    // Update local reactive `WEB_BOOKMARKS` list immediately (deduping by `(pubkey, d_tag)`).
    upsert_local_webbookmark(event);
    Ok(())
}

fn upsert_local_webbookmark(event: Event) {
    let target_d = get_url(&event);
    let mut bookmarks = WEB_BOOKMARKS.resolve().data().peek().clone();
    bookmarks.retain(|existing| {
        !(existing.id == event.id
            || (existing.pubkey == event.pubkey
                && target_d.is_some()
                && get_url(existing) == target_d))
    });
    bookmarks.insert(0, event);
    *WEB_BOOKMARKS.resolve().data().write() = bookmarks;
}
/// Update an existing web bookmark (creates new event with same URL)
///
/// Since web bookmarks are addressable events (same URL = same 'd' tag),
/// publishing a new event with the same URL will replace the old one.
pub async fn update_webbookmark(
    url: String,
    title: Option<String>,
    description: Option<String>,
    image_url: Option<String>,
    published_at: Option<u64>,
    hashtags: Vec<String>,
) -> Result<(), String> {
    add_webbookmark(url, title, description, image_url, published_at, hashtags).await
}
/// Delete a web bookmark by publishing a deletion event
pub async fn delete_webbookmark(event: &Event) -> Result<(), String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    log::info!("Deleting web bookmark: {}", event.id);
    use nostr::nips::nip09::EventDeletionRequest;
    let mut request = EventDeletionRequest::new().id(event.id);
    if let Some(d_tag) = event.tags.identifier() {
        let coord = nostr::nips::nip01::Coordinate::new(Kind::WebBookmark, event.pubkey)
            .identifier(d_tag);
        request = request.coordinate(coord);
    }
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", vec![Kind::WebBookmark.as_u16().to_string()]));
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("webbookmark".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    log::info!("Web bookmark deleted");
    let target_d = get_url(event);
    let mut bookmarks = WEB_BOOKMARKS.resolve().data().read().clone();
    bookmarks.retain(|e| {
        !(e.id == event.id
            || (e.pubkey == event.pubkey && target_d.is_some() && get_url(e) == target_d))
    });
    *WEB_BOOKMARKS.resolve().data().write() = bookmarks;
    Ok(())
}
/// The `t` tags that mark a bookmark as a favorite, or as archived.
const FAVORITE_HASHTAG: &str = "favorite";
const ARCHIVED_HASHTAG: &str = "archived";

/// The change that puts one hashtag on a bookmark, or takes it off.
fn set_hashtag(hashtag: &str, present: bool) -> ListMutation {
    if present {
        ListMutation::add(Tag::hashtag(hashtag))
    } else {
        let hashtag = hashtag.to_string();
        ListMutation::remove_where(move |tag| {
            tag.kind() == "t" && tag.content() == Some(hashtag.as_str())
        })
    }
}

/// Put one hashtag on a bookmark — or take it off — on the bookmark's
/// newest verified version, so everything else it carries stays: a field
/// another client wrote, an image, the other hashtags. (A rebuild from the
/// copy in memory dropped whatever that copy did not know.)
async fn set_bookmark_hashtag(url: &str, hashtag: &str, present: bool) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let published = publish_verified_replaceable(
        Kind::WebBookmark,
        Some(url.to_string()),
        set_hashtag(hashtag, present),
        QueueEventType::Other("webbookmark".to_string()),
    )
    .await
    .map_err(|e| e.to_string())?;
    // Reflect the updated event in local `WEB_BOOKMARKS` if stored in local DB.
    if let Some(client) = nostr_client::get_client()
        && let Ok(Some(updated)) = client.database().event_by_id(&published.event_id).await
    {
        upsert_local_webbookmark(updated);
    }
    Ok(())
}

/// Set a bookmark's favorite status (the `favorite` hashtag).
pub async fn toggle_favorite(event: &Event, is_favorite: bool) -> Result<(), String> {
    let url = get_url(event).ok_or("Bookmark missing URL")?;
    set_bookmark_hashtag(&url, FAVORITE_HASHTAG, is_favorite).await
}

/// Set a bookmark's archived status (the `archived` hashtag).
pub async fn toggle_archived(event: &Event, is_archived: bool) -> Result<(), String> {
    let url = get_url(event).ok_or("Bookmark missing URL")?;
    set_bookmark_hashtag(&url, ARCHIVED_HASHTAG, is_archived).await
}

/// Clone another user's NIP-B0 web bookmark into the current user's library,
/// preserving title, description, cover image, and non-system hashtags.
pub async fn save_foreign_webbookmark(event: &Event) -> Result<(), String> {
    let url = get_url(event).ok_or("Bookmark missing URL")?;
    let title = get_title(event);
    let description = if event.content.trim().is_empty() {
        None
    } else {
        Some(event.content.clone())
    };
    let image = get_image(event).filter(|u| crate::utils::validation::is_valid_http_url(u));
    let hashtags = get_display_hashtags(event);
    add_webbookmark(url, title, description, image, None, hashtags).await
}

/// Build a safe validated `http(s)://` URL string from a NIP-B0 `d` tag.
pub fn safe_full_url(raw_d_tag: &str) -> Option<String> {
    let trimmed = raw_d_tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    let full = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    crate::utils::validation::is_valid_http_url(&full).then_some(full)
}

/// Check if a bookmark is favorited
pub fn is_favorite(event: &Event) -> bool {
    get_hashtags(event).contains(&"favorite".to_string())
}
/// Check if a bookmark is archived
pub fn is_archived(event: &Event) -> bool {
    get_hashtags(event).contains(&"archived".to_string())
}
/// Get URL from web bookmark event (without scheme as per NIP-B0)
pub fn get_url(event: &Event) -> Option<String> {
    event.tags.identifier().map(|s| s.to_string())
}
/// Get title from web bookmark event
pub fn get_title(event: &Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "title")
        .and_then(|tag| tag.content().map(|s| s.to_string()))
}
/// Get published_at timestamp from web bookmark event
pub fn get_published_at(event: &Event) -> Option<Timestamp> {
    use std::str::FromStr;
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "published_at")
        .and_then(|tag| tag.content())
        .and_then(|ts| Timestamp::from_str(ts).ok())
}
/// Get hashtags from web bookmark event (excluding special tags like 'favorite' and 'archived')
pub fn get_hashtags(event: &Event) -> Vec<String> {
    event.tags.hashtags().map(|s| s.to_string()).collect()
}
/// Get hashtags for display (excluding special system tags)
pub fn get_display_hashtags(event: &Event) -> Vec<String> {
    get_hashtags(event)
        .into_iter()
        .filter(|tag| tag != "favorite" && tag != "archived")
        .collect()
}
/// Get image URL from custom image tag
pub fn get_image(event: &Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "image")
        .and_then(|tag| tag.content().map(|s| s.to_string()))
}
fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let p = prefix.as_bytes();
    if input.len() >= p.len() && input.as_bytes()[..p.len()].eq_ignore_ascii_case(p) {
        input.get(p.len()..)
    } else {
        None
    }
}

/// Extract domain from URL (for display purposes)
pub fn get_domain(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = strip_ascii_prefix_ignore_case(trimmed, "https://")
        .or_else(|| strip_ascii_prefix_ignore_case(trimmed, "http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}
/// Load the current signed-in user's own web bookmarks (`kind 39701`).
pub async fn load_my_webbookmarks(
    until: Option<u64>,
    limit: usize,
) -> Result<Vec<Event>, String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let mut filter = Filter::new()
        .kind(Kind::WebBookmark)
        .author(pubkey)
        .limit(limit);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(events) => {
            let mut bookmarks: Vec<Event> = events.into_iter().collect();
            bookmarks.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            Ok(bookmarks)
        }
        Err(e) => {
            log::error!("Failed to fetch my web bookmarks: {}", e);
            Err(format!("Failed to fetch your web bookmarks: {}", e))
        }
    }
}

/// Load web bookmarks from followed users with pagination
pub async fn load_following_webbookmarks(
    until: Option<u64>,
    limit: usize,
) -> Result<Vec<Event>, String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    log::info!("Loading following web bookmarks (until: {:?})", until);
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!("Failed to fetch contacts: {}, falling back to empty", e);
            return Ok(Vec::new());
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone");
        return Ok(Vec::new());
    }
    log::info!("User follows {} accounts", contacts.len());
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys");
        return Ok(Vec::new());
    }
    let mut filter = Filter::new()
        .kind(Kind::WebBookmark)
        .authors(authors)
        .limit(limit);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    log::info!(
        "Fetching web bookmarks from {} followed accounts",
        filter.authors.as_ref().map(|a| a.len()).unwrap_or(0)
    );
    match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(events) => {
            let mut bookmarks: Vec<Event> = events.into_iter().collect();
            bookmarks.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Loaded {} web bookmarks from following", bookmarks.len());
            Ok(bookmarks)
        }
        Err(e) => {
            log::error!("Failed to fetch following web bookmarks: {}", e);
            Err(format!("Failed to fetch following web bookmarks: {}", e))
        }
    }
}
/// Load global web bookmarks with pagination
pub async fn load_global_webbookmarks(
    until: Option<u64>,
    limit: usize,
) -> Result<Vec<Event>, String> {
    log::info!("Loading global web bookmarks (until: {:?})", until);
    let mut filter = Filter::new().kind(Kind::WebBookmark).limit(limit);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(events) => {
            let mut bookmarks: Vec<Event> = events.into_iter().collect();
            bookmarks.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Loaded {} global web bookmarks", bookmarks.len());
            Ok(bookmarks)
        }
        Err(e) => {
            log::error!("Failed to fetch global web bookmarks: {}", e);
            Err(format!("Failed to fetch global web bookmarks: {}", e))
        }
    }
}

/// Normalize a user-provided URL into its NIP-B0 `d`-tag form: the scheme is
/// omitted ONLY for `https` (spec: "all characters before the hostname should
/// be omitted if the scheme is https"). Other schemes (`http://`, `gemini://`,
/// `magnet:` …) are preserved verbatim so readers reconstruct the exact
/// resource and http/https bookmarks don't collide under one addressable
/// coordinate.
pub fn normalize_bookmark_url(url: &str) -> String {
    let trimmed = url.trim();
    strip_ascii_prefix_ignore_case(trimmed, "https://")
        .unwrap_or(trimmed)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

    #[test]
    fn normalize_strips_only_https_scheme() {
        assert_eq!(normalize_bookmark_url("https://alice.blog/post"), "alice.blog/post");
        // http keeps its scheme — stripping it would silently rewrite the
        // bookmarked resource and fork foreign bookmarks on re-save.
        assert_eq!(normalize_bookmark_url("http://alice.blog/post"), "http://alice.blog/post");
        // Non-http schemes are kept whole (NIP-B0 allows any URI).
        assert_eq!(normalize_bookmark_url("gemini://alice.blog/post"), "gemini://alice.blog/post");
        assert_eq!(normalize_bookmark_url("magnet:?xt=urn:btih:abc"), "magnet:?xt=urn:btih:abc");
        // Already-normalized and bare inputs pass through; whitespace trimmed.
        assert_eq!(normalize_bookmark_url("alice.blog/post"), "alice.blog/post");
        assert_eq!(normalize_bookmark_url("  https://alice.blog  "), "alice.blog");
    }

    /// Favoriting is one hashtag's worth of a delta on the whole bookmark.
    /// It used to rebuild the bookmark from the copy in memory, dropping any
    /// field that copy did not carry.
    #[test]
    fn favoriting_is_one_hashtag_of_a_delta() {
        let keys = nostr::key::Keys::generate();
        let bookmark = EventBuilder::new(Kind::WebBookmark, "A description")
            .tags(vec![
                Tag::identifier("example.test/page"),
                Tag::custom("title", ["A title".to_string()]),
                Tag::custom("image", ["https://example.test/a.png".to_string()]),
                Tag::hashtag("rust"),
                Tag::custom("x", ["not-read-by-this-client".to_string()]),
            ])
            .finalize(&keys)
            .unwrap();
        let d = get_url(&bookmark).unwrap();

        let favorited = preview_mutation(
            Some(&bookmark),
            &set_hashtag(FAVORITE_HASHTAG, true),
            Some(&d),
        );
        assert!(is_favorite(&EventBuilder::new(Kind::WebBookmark, "")
            .tags(favorited.clone())
            .finalize(&keys)
            .unwrap()));
        assert_eq!(favorited.iter().filter(|tag| tag.kind() == "t").count(), 2);
        assert_eq!(favorited.len(), bookmark.tags.len() + 1);

        // Un-favoriting takes that one tag and nothing else.
        let unfavorited = preview_mutation(
            Some(&bookmark),
            &set_hashtag(FAVORITE_HASHTAG, false),
            Some(&d),
        );
        assert_eq!(unfavorited.len(), bookmark.tags.len());
        assert_eq!(unfavorited.iter().filter(|tag| tag.kind() == "t").count(), 1);

        // Archiving / un-archiving is likewise a delta on the whole bookmark.
        let archived = preview_mutation(
            Some(&bookmark),
            &set_hashtag(ARCHIVED_HASHTAG, true),
            Some(&d),
        );
        assert!(is_archived(
            &EventBuilder::new(Kind::WebBookmark, "")
                .tags(archived)
                .finalize(&keys)
                .unwrap()
        ));
    }

    #[test]
    fn safe_full_url_rejects_non_http_schemes() {
        assert_eq!(
            safe_full_url("nostr.blue/docs"),
            Some("https://nostr.blue/docs".to_string())
        );
        assert_eq!(
            safe_full_url("http://example.com/a"),
            Some("http://example.com/a".to_string())
        );
        assert_eq!(safe_full_url("javascript:alert(1)"), None);
        assert_eq!(safe_full_url("data:text/html,hi"), None);
    }

    #[test]
    fn multibyte_utf8_bookmark_urls_never_panic() {
        assert_eq!(get_domain("🔥🔥🔥/path"), "🔥🔥🔥");
        assert_eq!(get_domain("ééééééé.example/page"), "ééééééé.example");
        assert_eq!(get_domain("HTTPS://Example.COM/foo"), "Example.COM");
        assert_eq!(get_domain("HTTP://example.com/foo"), "example.com");
        assert_eq!(normalize_bookmark_url("🔥🔥🔥/post"), "🔥🔥🔥/post");
        assert_eq!(normalize_bookmark_url("ééééééé/post"), "ééééééé/post");
        assert_eq!(normalize_bookmark_url("HTTPS://alice.blog/post"), "alice.blog/post");
    }
}
