//! The set is one addressable event: the first subscription creates it, and
//! every change after that is a delta on its newest verified version
//! (`replaceable_publish::publish_verified_replaceable`), never a rebuild
//! from the list in memory — so a subscription added on another device
//! survives an edit made here.

use crate::stores::audio::podcast_favorites;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation, Published};
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, FromBech32, Kind, Tag};
use nostrblue_protocol::audio::opml::{export_opml, OpmlFeed};
use nostrblue_protocol::audio::pc20_favorites::Pc20Medium;
use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const LIST_KIND: u16 = 30003;
const F4_FAVORITES_KIND: u16 = 10054;
const D_TAG: &str = "podcast-subscriptions";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PodcastSubscription {
    pub podcast_guid: Option<String>,
    pub podcast_id: Option<u64>,
    pub feed_url: Option<String>,
    pub nostr_coordinate: Option<String>,
    pub relay_hint: Option<String>,
    pub title: Option<String>,
    pub image: Option<String>,
}

impl PodcastSubscription {
    pub fn from_rss(
        podcast_guid: String,
        podcast_id: Option<u64>,
        feed_url: Option<String>,
    ) -> Self {
        Self {
            podcast_guid: Some(podcast_guid),
            podcast_id,
            feed_url,
            nostr_coordinate: None,
            relay_hint: None,
            title: None,
            image: None,
        }
    }

    pub fn from_nostr(coordinate: String, relay_hint: Option<String>) -> Self {
        Self {
            podcast_guid: None,
            podcast_id: None,
            feed_url: None,
            nostr_coordinate: Some(coordinate),
            relay_hint,
            title: None,
            image: None,
        }
    }

    pub fn id(&self) -> Option<String> {
        if let Some(ref guid) = self.podcast_guid {
            Some(guid.clone())
        } else if let Some(ref coordinate) = self.nostr_coordinate {
            Some(coordinate.clone())
        } else {
            log::warn!("Invalid subscription: no podcast_guid or nostr_coordinate");
            None
        }
    }

    pub fn numeric_id(&self) -> Option<u64> {
        self.podcast_id
    }

    pub fn is_rss(&self) -> bool {
        self.podcast_guid.is_some()
    }

    pub fn is_nostr(&self) -> bool {
        self.nostr_coordinate.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Store, Default)]
pub struct PodcastSubscriptionState {
    pub subscriptions: Vec<PodcastSubscription>,
    pub loading: bool,
    pub error: Option<String>,
    pub loaded: bool,
}

pub static PODCAST_SUBS: GlobalStore<PodcastSubscriptionState> =
    Global::new(PodcastSubscriptionState::default);

/// Reset the subscriptions store (logout): the kind-30003 list is re-fetched
/// for the next account.
pub fn reset() {
    *PODCAST_SUBS.write() = PodcastSubscriptionState::default();
}

pub fn get_categories() -> Vec<PodcastCategory> {
    vec![
        PodcastCategory::new("Technology", "Coding, gadgets, and digital trends"),
        PodcastCategory::new("Business", "Finance, entrepreneurship, and markets"),
        PodcastCategory::new("News", "Current events and journalism"),
        PodcastCategory::new("Science", "Research, discoveries, and nature"),
        PodcastCategory::new("Education", "Learning and self-improvement"),
        PodcastCategory::new("True Crime", "Investigations and mysteries"),
        PodcastCategory::new("Comedy", "Humor and entertainment"),
        PodcastCategory::new("Sports", "Games, athletes, and competition"),
        PodcastCategory::new("Health", "Wellness and fitness"),
        PodcastCategory::new("Society", "Culture and social issues"),
    ]
}

#[derive(Clone, Debug, PartialEq)]
pub struct PodcastCategory {
    pub name: &'static str,
    pub description: &'static str,
}

impl PodcastCategory {
    pub const fn new(name: &'static str, description: &'static str) -> Self {
        Self { name, description }
    }
}

pub async fn fetch_subscriptions() -> Result<Vec<PodcastSubscription>, String> {
    log::info!("Fetching podcast subscriptions from Nostr (NIP-51 Kind 30003)...");
    {
        let mut state = PODCAST_SUBS.write();
        state.loading = true;
        state.error = None;
    }
    if !auth_store::is_authenticated() {
        log::info!("Not authenticated, no subscriptions to fetch");
        let mut state = PODCAST_SUBS.write();
        state.loading = false;
        state.loaded = true;
        return Ok(Vec::new());
    }
    let client = match nostr_client::NOSTR_CLIENT.read().as_ref() {
        Some(c) => c.clone(),
        None => {
            let err = "Client not initialized".to_string();
            log::warn!("{}", err);
            let mut state = PODCAST_SUBS.write();
            state.loading = false;
            state.loaded = true;
            state.error = Some(err.clone());
            return Err(err);
        }
    };
    let pubkey_str = auth_store::AUTH_STATE.read()
        .pubkey
        .clone()
        .ok_or_else(|| {
            let err = "No pubkey".to_string();
            log::warn!("{}", err);
            {
                let mut state = PODCAST_SUBS.write();
                state.loading = false;
                state.loaded = true;
                state.error = Some(err.clone());
            }
            err
        })?;
    let pubkey = match nostr::key::PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| nostr::key::PublicKey::from_hex(&pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            let err = format!("Invalid pubkey: {}", e);
            log::warn!("{}", err);
            let mut state = PODCAST_SUBS.write();
            state.loading = false;
            state.loaded = true;
            state.error = Some(err.clone());
            return Err(err);
        }
    };
    relay::wait_for_user_relays(Duration::from_secs(10), "podcast subscriptions").await;
    let filter_30003 = Filter::new()
        .author(pubkey)
        .kind(Kind::from(LIST_KIND))
        .identifier(D_TAG)
        .limit(5);
    let filter_10054 = Filter::new()
        .author(pubkey)
        .kind(Kind::from(F4_FAVORITES_KIND))
        .limit(5);
    nostr_client::ensure_relays_ready(&client).await;
    let mut subscriptions = match nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter_30003, filter_10054]),
        nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            let newest_30003 = events
                .iter()
                .filter(|e| e.kind == Kind::from(LIST_KIND))
                .max_by_key(|event| event.created_at);
            let newest_10054 = events
                .iter()
                .filter(|e| e.kind == Kind::from(F4_FAVORITES_KIND))
                .max_by_key(|event| event.created_at);
            let mut merged = Vec::new();
            let mut seen_ids: HashSet<String> = HashSet::new();
            if let Some(event) = newest_30003 {
                log::info!("Found podcast subscriptions event (30003): {}", event.id);
                for sub in parse_subscription_tags(event.tags.iter()) {
                    if let Some(id) = sub.id()
                        && seen_ids.insert(id.to_lowercase())
                    {
                        merged.push(sub);
                    }
                }
            }
            if let Some(event) = newest_10054 {
                log::info!("Found NIP-F4 podcast favorites event (10054): {}", event.id);
                for sub in parse_f4_favorite_tags(event.tags.iter()) {
                    if let Some(id) = sub.id()
                        && seen_ids.insert(id.to_lowercase())
                    {
                        merged.push(sub);
                    }
                }
            }
            merged
        }
        Err(e) => {
            let error_msg = format!("Fetch error: {}", e);
            log::warn!("Failed to fetch subscriptions: {}", e);
            {
                let mut state = PODCAST_SUBS.write();
                state.error = Some(error_msg.clone());
                state.loading = false;
            }
            return Err(error_msg);
        }
    };

    // Merge cross-app Podcasting 2.0 `kind 10333` podcast follows cleanly.
    if let Ok(pc20_doc) = podcast_favorites::fetch_favorites().await {
        let mut seen_ids: HashSet<String> = subscriptions
            .iter()
            .filter_map(|s| s.id().map(|id| id.to_lowercase()))
            .collect();
        for guid in pc20_doc.feed_guids(Pc20Medium::Podcast) {
            if seen_ids.insert(guid.to_lowercase()) {
                subscriptions.push(PodcastSubscription::from_rss(guid, None, None));
            }
        }
    }

    // Hydrate cached feed URLs / titles / images from local SQLite show_cache on native
    // so auto-sync & Android Auto never see empty titles after restart.
    #[cfg(feature = "native")]
    {
        if let Ok(cached_shows) = crate::stores::downloads::db::get_shows().await {
            for sub in &mut subscriptions {
                if let Some(sub_id) = sub.id()
                    && let Some((cache, _)) = cached_shows
                        .iter()
                        .find(|(c, _)| c.show_key == sub_id || c.feed_url.as_deref() == sub.feed_url.as_deref())
                {
                    if sub.feed_url.is_none() {
                        sub.feed_url = cache.feed_url.clone();
                    }
                    if sub.title.is_none() {
                        sub.title = cache.title.clone().filter(|t| !t.is_empty());
                    }
                    if sub.image.is_none() {
                        sub.image = cache.image.clone();
                    }
                }
            }
        }
    }

    {
        let mut state = PODCAST_SUBS.write();
        state.subscriptions = subscriptions.clone();
        state.loading = false;
        state.loaded = true;
    }
    mirror_subscriptions_browse_cache(&subscriptions);
    Ok(subscriptions)
}

/// Mirror subscriptions to Android Auto browse cache off the main thread (`android_auto` only).
fn mirror_subscriptions_browse_cache(subscriptions: &[PodcastSubscription]) {
    #[cfg(feature = "android_auto")]
    {
        if let Ok(subs_json) = serde_json::to_string(subscriptions) {
            std::mem::drop(tokio::task::spawn_blocking(move || {
                let _ = crate::platform::android_media::save_browse_cache(
                    "subscriptions",
                    &subs_json,
                );
            }));
        }
    }
    #[cfg(not(feature = "android_auto"))]
    {
        let _ = subscriptions;
    }
}

/// Parse NIP-F4 kind 10054 podcast favorites (`p` tags for pubkeys, `a` coordinates,
/// `i` podcast:guid tags).
fn parse_f4_favorite_tags<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> Vec<PodcastSubscription> {
    let mut out = Vec::new();
    for tag in tags {
        let slice: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
        match slice.as_slice() {
            ["i", id, ..] => {
                if let Some(guid) = id.strip_prefix("podcast:guid:") {
                    out.push(PodcastSubscription::from_rss(guid.to_string(), None, None));
                }
            }
            ["a", coordinate] => {
                out.push(PodcastSubscription::from_nostr(coordinate.to_string(), None));
            }
            ["a", coordinate, relay_hint, ..] => {
                out.push(PodcastSubscription::from_nostr(
                    coordinate.to_string(),
                    (!relay_hint.is_empty()).then(|| relay_hint.to_string()),
                ));
            }
            ["p", pubkey_hex, ..] if pubkey_hex.len() == 64 => {
                out.push(PodcastSubscription::from_nostr(
                    format!("10154:{pubkey_hex}:"),
                    slice.get(2).filter(|r| !r.is_empty()).map(|r| r.to_string()),
                ));
            }
            _ => {}
        }
    }
    out
}

/// The subscriptions a list's tags hold, in list order (pure).
fn parse_subscription_tags<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> Vec<PodcastSubscription> {
    let mut subscriptions = Vec::new();
    for tag in tags {
        let tag_vec: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
        match tag_vec.as_slice() {
            ["i", identifier] | ["i", identifier, _] => {
                if let Some(guid) = identifier.strip_prefix("podcast:guid:") {
                    subscriptions.push(PodcastSubscription::from_rss(guid.to_string(), None, None));
                }
            }
            ["r", podcast_id_str] => {
                log::warn!(
                    "Found legacy r tag with numeric ID: {}. Consider re-subscribing for NIP-73 compliance.",
                    podcast_id_str
                );
            }
            ["a", coordinate] => {
                subscriptions.push(PodcastSubscription::from_nostr(
                    coordinate.to_string(),
                    None,
                ));
            }
            ["a", coordinate, relay_hint] => {
                subscriptions.push(PodcastSubscription::from_nostr(
                    coordinate.to_string(),
                    Some(relay_hint.to_string()),
                ));
            }
            _ => {}
        }
    }
    subscriptions
}

/// The set's `title` tag, created with the set and kept after.
const LIST_TITLE: &str = "My Podcast Subscriptions";

/// The change that subscribes to an RSS podcast by its GUID. The set's own
/// tags — `title`, and `k` saying what its `i` entries name — come with its
/// first entry and stay.
fn add_rss_subscription_tag(podcast_guid: &str) -> ListMutation {
    ListMutation::add(Tag::custom(
        "i",
        [format!("podcast:guid:{podcast_guid}")],
    ))
    .and_add_tag_unless(
        Tag::custom("title", [LIST_TITLE]),
        |tag| tag.kind() == "title",
    )
    .and_add_tag_unless(Tag::custom("k", ["podcast:guid"]), |tag| tag.kind() == "k")
}

/// The change that subscribes to a Nostr podcast. An entry already naming
/// the coordinate is left exactly as it is, relay hint included.
fn add_nostr_subscription_tag(coordinate: &str, relay_hint: Option<&str>) -> ListMutation {
    let coordinate = coordinate.to_string();
    let mut values = vec![coordinate.clone()];
    if let Some(relay) = relay_hint {
        values.push(relay.to_string());
    }
    ListMutation::add_tag_unless(Tag::custom("a", values), move |tag| {
        tag.kind() == "a" && tag.content() == Some(coordinate.as_str())
    })
    .and_add_tag_unless(
        Tag::custom("title", [LIST_TITLE]),
        |tag| tag.kind() == "title",
    )
}

/// The change that unsubscribes from `id` — a GUID or a coordinate: every
/// entry naming it, and nothing else.
fn remove_subscription_tag(id: &str) -> ListMutation {
    let id = id.to_string();
    let guid = format!("podcast:guid:{id}");
    ListMutation::remove_where(move |tag| match tag.kind() {
        "i" => tag.content() == Some(guid.as_str()),
        "a" => tag.content() == Some(id.as_str()),
        _ => false,
    })
}

/// Publish one change to the set on its newest verified version.
async fn publish_change(mutation: ListMutation) -> Result<Published, String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    nostr_client::ensure_relays_ready(&client).await;
    let published = publish_verified_replaceable(
        Kind::from(LIST_KIND),
        Some(D_TAG.to_string()),
        mutation,
        QueueEventType::Other("podcast".to_string()),
    )
    .await
    .map_err(|e| e.to_string())?;
    log::info!(
        "Podcast subscriptions change published as {}",
        published.event_id
    );
    Ok(published)
}

/// Keep what the caller knows about an RSS podcast that the wire does not
/// carry (a podcast-index id, a feed URL): for this session, as before.
fn remember_rss(podcast_guid: &str, podcast_id: Option<u64>, feed_url: Option<&str>) {
    if podcast_id.is_some() || feed_url.is_some() {
        let mut state = PODCAST_SUBS.write();
        state
            .subscriptions
            .retain(|s| s.id().as_deref() != Some(podcast_guid));
        state.subscriptions.push(PodcastSubscription::from_rss(
            podcast_guid.to_string(),
            podcast_id,
            feed_url.map(String::from),
        ));
    }
}

/// Show the subscriptions as the published set holds them — so the list in
/// memory is what is on the user's relays, not what this device last
/// computed — keeping what memory knows about each entry.
fn show_published(tags: &[Tag]) {
    let known = PODCAST_SUBS.read().subscriptions.clone();
    let subscriptions: Vec<PodcastSubscription> = parse_subscription_tags(tags.iter())
        .into_iter()
        .map(|subscription| {
            known
                .iter()
                .find(|k| k.id() == subscription.id())
                .cloned()
                .unwrap_or(subscription)
        })
        .collect();
    {
        let mut state = PODCAST_SUBS.write();
        state.subscriptions = subscriptions.clone();
    }
    mirror_subscriptions_browse_cache(&subscriptions);
}

pub async fn add_rss_subscription(
    podcast_guid: &str,
    podcast_id: Option<u64>,
    feed_url: Option<&str>,
) -> Result<(), String> {
    log::info!(
        "Adding RSS subscription: guid={}, id={:?}",
        podcast_guid,
        podcast_id
    );
    if is_subscribed(podcast_guid) {
        return Err("Already subscribed to this podcast".to_string());
    }
    let published = publish_change(add_rss_subscription_tag(podcast_guid)).await?;
    remember_rss(podcast_guid, podcast_id, feed_url);
    show_published(&published.tags);
    // Best-effort cross-app mirror to Podcasting 2.0 `kind 10333`.
    let guid_mirror = podcast_guid.to_string();
    crate::platform::spawn::spawn_forever_catch_unwind("pc20-mirror-add", async move {
        if let Err(e) = podcast_favorites::add_feed(Pc20Medium::Podcast, &guid_mirror).await {
            log::debug!("kind 10333 mirror add skipped: {e}");
        }
    });
    Ok(())
}

pub async fn add_nostr_subscription(
    coordinate: &str,
    relay_hint: Option<&str>,
) -> Result<(), String> {
    log::info!("Adding Nostr subscription: {}", coordinate);
    if is_subscribed(coordinate) {
        return Err("Already subscribed to this podcast".to_string());
    }
    let published = publish_change(add_nostr_subscription_tag(coordinate, relay_hint)).await?;
    show_published(&published.tags);
    Ok(())
}

pub async fn remove_subscription(id: &str) -> Result<(), String> {
    log::info!("Removing subscription: {}", id);
    let was_rss = PODCAST_SUBS
        .peek()
        .subscriptions
        .iter()
        .any(|s| s.podcast_guid.as_deref() == Some(id));
    let published = publish_change(remove_subscription_tag(id)).await?;
    show_published(&published.tags);
    if was_rss {
        let guid_mirror = id.to_string();
        crate::platform::spawn::spawn_forever_catch_unwind("pc20-mirror-remove", async move {
            if let Err(e) = podcast_favorites::remove_feed(Pc20Medium::Podcast, &guid_mirror).await
            {
                log::debug!("kind 10333 mirror remove skipped: {e}");
            }
        });
    }
    Ok(())
}

/// Result summary for a batch OPML 2.0 import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpmlImportReport {
    pub subscribed: usize,
    pub already_subscribed: usize,
    pub failed: Vec<(String, String)>,
}

/// Import selected OPML 2.0 feeds: resolves each feed URL via Podcast Index
/// (trying https/http + `add_feed_by_url`), falling back to direct RSS feed
/// parsing to obtain a GUID/feed identity when unlisted.
pub async fn import_opml_feeds(feeds: &[OpmlFeed]) -> OpmlImportReport {
    let mut report = OpmlImportReport::default();
    let has_signer = nostr_client::has_signer();
    for feed in feeds {
        let url = feed.xml_url.trim();
        if url.is_empty() {
            continue;
        }
        let mut resolved_guid: Option<String> = None;
        let mut resolved_id: Option<u64> = None;
        let mut resolved_title = feed.title.clone();
        let mut resolved_image: Option<String> = None;

        if has_signer {
            if let Ok(pi_feed) = crate::services::podcast_index::get_podcast_by_url(url).await {
                resolved_guid = pi_feed.podcast_guid.clone();
                resolved_id = Some(pi_feed.id);
                if !pi_feed.title.is_empty() {
                    resolved_title = pi_feed.title.clone();
                }
                resolved_image = pi_feed.get_image().map(String::from);
            } else if let Some(alt_url) = swap_http_scheme(url)
                && let Ok(pi_feed) =
                    crate::services::podcast_index::get_podcast_by_url(&alt_url).await
            {
                resolved_guid = pi_feed.podcast_guid.clone();
                resolved_id = Some(pi_feed.id);
                if !pi_feed.title.is_empty() {
                    resolved_title = pi_feed.title.clone();
                }
                resolved_image = pi_feed.get_image().map(String::from);
            } else if crate::services::podcast_index::add_feed_by_url(url)
                .await
                .is_ok()
                && let Ok(pi_feed) = crate::services::podcast_index::get_podcast_by_url(url).await
            {
                resolved_guid = pi_feed.podcast_guid.clone();
                resolved_id = Some(pi_feed.id);
                if !pi_feed.title.is_empty() {
                    resolved_title = pi_feed.title.clone();
                }
                resolved_image = pi_feed.get_image().map(String::from);
            }
        }

        // Direct RSS fallback for unlisted feeds or when PI has no GUID yet.
        if resolved_guid.is_none()
            && let Ok(rss) = crate::services::podcast_rss::fetch_podcast_feed(url).await
        {
            resolved_guid = if !rss.guid.trim().is_empty() {
                Some(rss.guid)
            } else {
                Some(crate::stores::downloads::identity::normalize_feed_url(url))
            };
            if !rss.title.is_empty() {
                resolved_title = rss.title.clone();
            }
            resolved_image = rss.image.clone();
        }

        let guid = resolved_guid
            .unwrap_or_else(|| crate::stores::downloads::identity::normalize_feed_url(url));

        if is_subscribed(&guid) {
            report.already_subscribed += 1;
            continue;
        }

        if has_signer {
            match add_rss_subscription(&guid, resolved_id, Some(url)).await {
                Ok(()) => {
                    update_subscription_metadata(&guid, Some(&resolved_title), resolved_image.as_deref(), Some(url));
                    report.subscribed += 1;
                }
                Err(e) => report.failed.push((resolved_title, e)),
            }
        } else {
            // Signed-out local session subscription (usable with OPML/RSS).
            let mut sub = PodcastSubscription::from_rss(guid.clone(), resolved_id, Some(url.to_string()));
            sub.title = Some(resolved_title);
            sub.image = resolved_image;
            PODCAST_SUBS.write().subscriptions.push(sub);
            report.subscribed += 1;
        }
    }
    report
}

fn swap_http_scheme(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("https://") {
        Some(format!("http://{rest}"))
    } else {
        url.strip_prefix("http://").map(|rest| format!("https://{rest}"))
    }
}

/// Update in-memory metadata (title/image/feed_url) for a subscribed podcast so
/// OPML export and Android Auto always have real show metadata.
pub fn update_subscription_metadata(
    id: &str,
    title: Option<&str>,
    image: Option<&str>,
    feed_url: Option<&str>,
) {
    let mut state = PODCAST_SUBS.write();
    if let Some(sub) = state
        .subscriptions
        .iter_mut()
        .find(|s| s.id().as_deref() == Some(id))
    {
        if let Some(t) = title.filter(|t| !t.is_empty()) {
            sub.title = Some(t.to_string());
        }
        if let Some(img) = image.filter(|i| !i.is_empty()) {
            sub.image = Some(img.to_string());
        }
        if let Some(u) = feed_url.filter(|u| !u.is_empty()) {
            sub.feed_url = Some(u.to_string());
        }
    }
    let snapshot = state.subscriptions.clone();
    drop(state);
    mirror_subscriptions_browse_cache(&snapshot);
}

/// Build an OPML 2.0 XML export of the user's RSS podcast subscriptions
/// (excluding any `music` / `musicL` feeds).
pub fn export_subscriptions_opml(hydrated_feeds: &[OpmlFeed]) -> String {
    if !hydrated_feeds.is_empty() {
        return export_opml("nostr.blue Podcast Subscriptions", hydrated_feeds);
    }
    let subs: Vec<OpmlFeed> = PODCAST_SUBS
        .peek()
        .subscriptions
        .iter()
        .filter_map(|s| {
            let xml_url = s.feed_url.clone()?;
            Some(OpmlFeed {
                title: s
                    .title
                    .clone()
                    .or_else(|| s.podcast_guid.clone())
                    .unwrap_or_else(|| xml_url.clone()),
                xml_url,
                html_url: None,
                category: None,
                medium: Some("podcast".to_string()),
            })
        })
        .collect();
    export_opml("nostr.blue Podcast Subscriptions", &subs)
}

pub fn get_subscriptions() -> Vec<PodcastSubscription> {
    PODCAST_SUBS.read().subscriptions.clone()
}

pub fn get_rss_subscriptions() -> Vec<PodcastSubscription> {
    PODCAST_SUBS
        .read()
        .subscriptions
        .iter()
        .filter(|s| s.is_rss())
        .cloned()
        .collect()
}

pub fn get_nostr_podcasts() -> Vec<String> {
    PODCAST_SUBS
        .read()
        .subscriptions
        .iter()
        .filter_map(|s| s.nostr_coordinate.clone())
        .collect()
}

pub fn is_subscribed(id: &str) -> bool {
    PODCAST_SUBS
        .read()
        .subscriptions
        .iter()
        .any(|s| s.id().as_deref() == Some(id))
}

pub fn is_loading() -> bool {
    PODCAST_SUBS.read().loading
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

    const GUID: &str = "4206-01-02-03-04-0506070809";
    const COORD: &str = "31238:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:podcast";
    const OTHER: &str = "31238:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:other";

    fn slices(tags: &[Tag]) -> Vec<Vec<&str>> {
        tags.iter()
            .map(|tag| tag.as_slice().iter().map(String::as_str).collect())
            .collect()
    }

    /// The first subscription creates the set with its own tags; one more is
    /// an entry, and nothing else on the list moves.
    #[test]
    fn a_subscription_is_one_entry_of_a_delta() {
        let first = preview_mutation(None, &add_rss_subscription_tag(GUID), Some(D_TAG));
        assert_eq!(
            slices(&first),
            vec![
                vec!["d", D_TAG],
                vec!["i", &format!("podcast:guid:{GUID}")],
                vec!["title", LIST_TITLE],
                vec!["k", "podcast:guid"],
            ]
        );

        let mut base = first.clone();
        base.push(Tag::custom("a", [COORD.to_string(), "wss://relay.example".to_string()]));
        base.push(Tag::custom("x", ["not-read-by-this-client"]));
        let added = preview_mutation(Some(&event(&base)), &add_rss_subscription_tag("second"), Some(D_TAG));
        assert_eq!(
            slices(&added),
            vec![
                vec!["d", D_TAG],
                vec!["i", &format!("podcast:guid:{GUID}")],
                vec!["title", LIST_TITLE],
                vec!["k", "podcast:guid"],
                vec!["a", COORD, "wss://relay.example"],
                vec!["x", "not-read-by-this-client"],
                vec!["i", "podcast:guid:second"],
            ]
        );

        // A coordinate already on the list keeps its relay hint.
        assert_eq!(
            preview_mutation(Some(&event(&base)), &add_nostr_subscription_tag(COORD, Some("wss://other.example")), Some(D_TAG)),
            base
        );
        let other = preview_mutation(Some(&event(&base)), &add_nostr_subscription_tag(OTHER, None), Some(D_TAG));
        assert_eq!(other.last().unwrap().as_slice(), vec!["a", OTHER]);

        // Unsubscribing takes the one entry it names.
        let base = other;
        let removed = preview_mutation(Some(&event(&base)), &remove_subscription_tag(GUID), Some(D_TAG));
        assert!(!slices(&removed).iter().any(|t| t[..2] == ["i", &format!("podcast:guid:{GUID}")]));
        assert!(slices(&removed).contains(&vec!["k", "podcast:guid"]));
        let removed = preview_mutation(Some(&event(&base)), &remove_subscription_tag(COORD), Some(D_TAG));
        assert!(!slices(&removed).iter().any(|t| t.len() >= 2 && t[1] == COORD));
        assert!(slices(&removed).iter().any(|t| t.len() >= 2 && t[1] == OTHER));
    }

    #[test]
    fn the_list_reads_back_as_it_is_written() {
        let tags = preview_mutation(None, &add_rss_subscription_tag(GUID), Some(D_TAG));
        let subscriptions = parse_subscription_tags(tags.iter());
        assert_eq!(subscriptions.len(), 1);
        assert!(subscriptions[0].is_rss());
        assert_eq!(subscriptions[0].id().as_deref(), Some(GUID));

        let tags = preview_mutation(Some(&event(&tags)), &add_nostr_subscription_tag(COORD, Some("wss://relay.example")), Some(D_TAG));
        let subscriptions = parse_subscription_tags(tags.iter());
        assert_eq!(subscriptions.len(), 2);
        assert_eq!(subscriptions[1].nostr_coordinate.as_deref(), Some(COORD));
        assert_eq!(subscriptions[1].relay_hint.as_deref(), Some("wss://relay.example"));
    }

    fn event(tags: &[Tag]) -> nostr::event::Event {
        EventBuilder::new(Kind::from(LIST_KIND), "")
            .tags(tags.to_vec())
            .finalize(&nostr::key::Keys::generate())
            .unwrap()
    }
}
