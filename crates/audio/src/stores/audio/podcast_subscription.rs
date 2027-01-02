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
    /// Subscriptions discovered from NIP-F4 `kind:10054` so publishing updates
    /// to the `kind:30003` bookmark set never wipes `10054`-only subscriptions.
    pub f4_subscriptions: Vec<PodcastSubscription>,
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
    let session_gen = auth_store::session_generation();
    log::info!("Fetching podcast subscriptions from Nostr (NIP-51 Kind 30003)...");
    {
        let mut state = PODCAST_SUBS.write();
        state.loading = true;
        state.error = None;
    }
    if !auth_store::AUTH_STATE.peek().is_authenticated {
        log::info!("Not authenticated, no subscriptions to fetch");
        let mut state = PODCAST_SUBS.write();
        state.loading = false;
        state.loaded = true;
        return Ok(Vec::new());
    }
    let pubkey_str = auth_store::AUTH_STATE
        .peek()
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
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    // Acquire client AFTER waiting for user relays so a client rebuild during
    // login/reconnect cannot leave this fetch on a closed pool.
    let client = match nostr_client::get_client() {
        Some(c) => c,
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
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    let fetch_result = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter_30003, filter_10054]),
        nostr_client::FetchProfile::Std,
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    let (mut subscriptions, f4_subscriptions) = match fetch_result {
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
            let mut f4_only = Vec::new();
            let mut seen_ids: HashSet<String> = HashSet::new();
            if let Some(event) = newest_30003 {
                log::info!("Found podcast subscriptions event (30003): {}", event.id);
                for sub in parse_subscription_tags(event.tags.iter()) {
                    if let Some(id) = sub.id()
                        && seen_ids.insert(id.trim().to_ascii_lowercase())
                    {
                        merged.push(sub);
                    }
                }
            }
            if let Some(event) = newest_10054 {
                log::info!("Found NIP-F4 podcast favorites event (10054): {}", event.id);
                for sub in parse_f4_favorite_tags(event.tags.iter()) {
                    f4_only.push(sub.clone());
                    if let Some(id) = sub.id()
                        && seen_ids.insert(id.trim().to_ascii_lowercase())
                    {
                        merged.push(sub);
                    }
                }
            }
            (merged, f4_only)
        }
        Err(e) => {
            let error_msg = format!("Fetch error: {}", e);
            log::warn!("Failed to fetch subscriptions: {}", e);
            {
                let mut state = PODCAST_SUBS.write();
                state.error = Some(error_msg.clone());
                state.loading = false;
                state.loaded = true;
            }
            return Err(error_msg);
        }
    };

    // Merge any already-loaded Podcasting 2.0 `kind 10333` podcast follows immediately
    // without blocking UI rendering on the 30s kind-10333 quorum retry ladder.
    let pc20_already_loaded = {
        let pc20_state = podcast_favorites::PC20_FAVORITES.peek();
        let mut seen_ids: HashSet<String> = subscriptions
            .iter()
            .filter_map(|s| s.id().map(|id| id.to_lowercase()))
            .collect();
        for guid in pc20_state.doc.feed_guids(Pc20Medium::Podcast) {
            if seen_ids.insert(guid.to_lowercase()) {
                subscriptions.push(PodcastSubscription::from_rss(guid, None, None));
            }
        }
        pc20_state.loaded
    };

    // Preserve any in-memory metadata already resolved earlier in this session.
    let prior_subs = PODCAST_SUBS.peek().subscriptions.clone();
    preserve_known_metadata(&mut subscriptions, &prior_subs);

    // Hydrate cached podcast_id / feed_url / title / image from local SQLite
    // show_cache on native so Library, auto-sync & Android Auto work after restart.
    #[cfg(feature = "native")]
    {
        let cached_shows_res = crate::stores::downloads::db::get_shows().await;
        if !auth_store::session_current(session_gen) {
            return Ok(Vec::new());
        }
        if let Ok(cached_shows) = cached_shows_res {
            hydrate_subscriptions_from_show_cache(&mut subscriptions, &cached_shows);
        }
    }

    if !auth_store::session_current(session_gen) {
        return Ok(Vec::new());
    }
    {
        let mut state = PODCAST_SUBS.write();
        state.subscriptions = subscriptions.clone();
        state.f4_subscriptions = f4_subscriptions;
        state.loading = false;
        state.loaded = true;
        state.error = None;
    }
    mirror_subscriptions_browse_cache(&subscriptions);

    // Refresh cross-app Podcasting 2.0 `kind 10333` follows in the background
    // so slow/sparse relays or the quorum retry ladder (`[2s, 8s, 20s]`) never
    // stall Inbox or Library for 30-50s.
    if !pc20_already_loaded && !podcast_favorites::PC20_FAVORITES.peek().loading {
        let expected_pubkey_hex = pubkey.to_hex();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "pc20-podcast-subs-merge",
            async move {
                let Ok(pc20_doc) = podcast_favorites::fetch_favorites().await else {
                    return;
                };
                if !auth_store::session_current(session_gen)
                    || dioxus::core::Runtime::try_current().is_none()
                    || !auth_store::AUTH_STATE.peek().is_authenticated
                {
                    return;
                }
                let active_pk = auth_store::AUTH_STATE.peek().pubkey.clone();
                let same_account = active_pk.as_deref().is_some_and(|raw| {
                    nostr::key::PublicKey::from_bech32(raw)
                        .or_else(|_| nostr::key::PublicKey::from_hex(raw))
                        .is_ok_and(|pk| pk.to_hex() == expected_pubkey_hex)
                });
                if !same_account {
                    return;
                }
                let new_guids = pc20_doc.feed_guids(Pc20Medium::Podcast);
                if new_guids.is_empty() {
                    return;
                }
                #[cfg_attr(not(feature = "native"), allow(unused_mut))]
                let mut additions: Vec<PodcastSubscription> = {
                    let existing = &PODCAST_SUBS.peek().subscriptions;
                    let mut seen_ids: HashSet<String> = existing
                        .iter()
                        .filter_map(|s| s.id().map(|id| id.to_lowercase()))
                        .collect();
                    new_guids
                        .into_iter()
                        .filter(|guid| seen_ids.insert(guid.to_lowercase()))
                        .map(|guid| PodcastSubscription::from_rss(guid, None, None))
                        .collect()
                };
                if additions.is_empty() {
                    return;
                }
                #[cfg(feature = "native")]
                {
                    let cached_shows_res = crate::stores::downloads::db::get_shows().await;
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    if let Ok(cached_shows) = cached_shows_res {
                        hydrate_subscriptions_from_show_cache(&mut additions, &cached_shows);
                    }
                }
                if !auth_store::session_current(session_gen)
                    || dioxus::core::Runtime::try_current().is_none()
                {
                    return;
                }
                let snapshot = {
                    let mut state = PODCAST_SUBS.write();
                    let mut seen_ids: HashSet<String> = state
                        .subscriptions
                        .iter()
                        .filter_map(|s| s.id().map(|id| id.to_lowercase()))
                        .collect();
                    for sub in additions {
                        if let Some(id) = sub.id()
                            && seen_ids.insert(id.to_lowercase())
                        {
                            state.subscriptions.push(sub);
                        }
                    }
                    state.subscriptions.clone()
                };
                mirror_subscriptions_browse_cache(&snapshot);
            },
        );
    }

    Ok(subscriptions)
}

/// Carry forward previously resolved local metadata (`podcast_id`, `feed_url`,
/// `title`, `image`) onto freshly parsed Nostr subscription stubs.
fn preserve_known_metadata(
    subscriptions: &mut [PodcastSubscription],
    known: &[PodcastSubscription],
) {
    for sub in subscriptions {
        let Some(sub_id) = sub.id() else {
            continue;
        };
        if let Some(prev) = known
            .iter()
            .find(|k| k.id().is_some_and(|kid| kid.eq_ignore_ascii_case(&sub_id)))
        {
            if sub.podcast_id.is_none() {
                sub.podcast_id = prev.podcast_id;
            }
            if sub.feed_url.is_none() {
                sub.feed_url = prev.feed_url.clone();
            }
            if sub.title.is_none() {
                sub.title = prev.title.clone();
            }
            if sub.image.is_none() {
                sub.image = prev.image.clone();
            }
        }
    }
}

/// Hydrate subscription metadata (`podcast_id`, `feed_url`, `title`, `image`)
/// from local SQLite `show_cache` rows on native platforms.
///
/// Matches by:
/// 1. `show_key` (bare ID, `rss:<id>`, or `nostr:<id>`),
/// 2. Serialized `sub_json` (`podcast_guid`, `nostr_coordinate`, or `podcast_id`),
/// 3. Normalized non-empty `feed_url` (never matching `None == None`).
#[cfg(any(feature = "native", test))]
fn hydrate_subscriptions_from_show_cache(
    subscriptions: &mut [PodcastSubscription],
    cached_shows: &[(crate::stores::downloads::model::ShowCacheEntry, Option<String>)],
) {
    use crate::stores::downloads::identity::normalize_feed_url;

    let parsed_rows: Vec<(
        &crate::stores::downloads::model::ShowCacheEntry,
        Option<PodcastSubscription>,
        Option<String>,
    )> = cached_shows
        .iter()
        .map(|(cache, sub_json)| {
            let parsed_sub = sub_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<PodcastSubscription>(json).ok());
            let norm_url = cache
                .feed_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(normalize_feed_url);
            (cache, parsed_sub, norm_url)
        })
        .collect();

    for sub in subscriptions {
        let sub_id_lower = sub.id().map(|id| id.to_lowercase());
        let sub_guid_lower = sub.podcast_guid.as_deref().map(str::to_lowercase);
        let sub_coord_lower = sub.nostr_coordinate.as_deref().map(str::to_lowercase);
        let sub_norm_url = sub
            .feed_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(normalize_feed_url);

        let matched = parsed_rows.iter().find(|(cache, parsed_sub, cache_norm_url)| {
            if let Some(ref id_lower) = sub_id_lower {
                let key_lower = cache.show_key.to_lowercase();
                if key_lower == *id_lower
                    || key_lower.strip_prefix("rss:") == Some(id_lower.as_str())
                    || key_lower.strip_prefix("nostr:") == Some(id_lower.as_str())
                {
                    return true;
                }
            }
            if let Some(cached_sub) = parsed_sub {
                if let (Some(sg), Some(cg)) = (&sub_guid_lower, cached_sub.podcast_guid.as_deref())
                    && cg.eq_ignore_ascii_case(sg)
                {
                    return true;
                }
                if let (Some(sc), Some(cc)) =
                    (&sub_coord_lower, cached_sub.nostr_coordinate.as_deref())
                    && cc.eq_ignore_ascii_case(sc)
                {
                    return true;
                }
                if sub.podcast_id.is_some() && cached_sub.podcast_id == sub.podcast_id {
                    return true;
                }
            }
            if let (Some(su), Some(cu)) = (&sub_norm_url, cache_norm_url)
                && su == cu
            {
                return true;
            }
            false
        });

        if let Some((cache, parsed_sub, _)) = matched {
            if sub.podcast_id.is_none()
                && let Some(cached_id) = parsed_sub.as_ref().and_then(|s| s.podcast_id)
            {
                sub.podcast_id = Some(cached_id);
            }
            if sub.feed_url.is_none() {
                sub.feed_url = cache
                    .feed_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(String::from)
                    .or_else(|| parsed_sub.as_ref().and_then(|s| s.feed_url.clone()));
            }
            if sub.title.is_none() {
                sub.title = cache
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(String::from)
                    .or_else(|| parsed_sub.as_ref().and_then(|s| s.title.clone()));
            }
            if sub.image.is_none() {
                sub.image = cache
                    .image
                    .as_deref()
                    .map(str::trim)
                    .filter(|i| !i.is_empty())
                    .map(String::from)
                    .or_else(|| parsed_sub.as_ref().and_then(|s| s.image.clone()));
            }
        }
    }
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
            ["i", identifier, ..] => {
                if let Some(guid) = identifier.trim().strip_prefix("podcast:guid:") {
                    let guid = guid.trim();
                    if !guid.is_empty() {
                        subscriptions.push(PodcastSubscription::from_rss(
                            guid.to_string(),
                            None,
                            None,
                        ));
                    }
                }
            }
            ["r", podcast_id_str, ..] => {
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
            ["a", coordinate, relay_hint, ..] => {
                subscriptions.push(PodcastSubscription::from_nostr(
                    coordinate.to_string(),
                    (!relay_hint.trim().is_empty()).then(|| relay_hint.to_string()),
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
    let target = podcast_guid.trim().to_string();
    ListMutation::add_tag_unless(
        Tag::custom("i", [format!("podcast:guid:{target}")]),
        move |tag| {
            tag.kind() == "i"
                && tag
                    .content()
                    .and_then(|v| v.trim().strip_prefix("podcast:guid:"))
                    .is_some_and(|g| g.trim().eq_ignore_ascii_case(&target))
        },
    )
    .and_add_tag_unless(
        Tag::custom("title", [LIST_TITLE]),
        |tag| tag.kind() == "title",
    )
    .and_add_tag_unless(Tag::custom("k", ["podcast:guid"]), |tag| tag.kind() == "k")
}

/// Batch delta adding multiple RSS GUIDs in a single `kind:30003` event publish.
fn add_rss_subscription_tags_batch(podcast_guids: &[String]) -> ListMutation {
    let mut mutation = ListMutation::default();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in podcast_guids {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_ascii_lowercase()) {
            continue;
        }
        let target = trimmed.to_string();
        mutation = mutation.and_add_tag_unless(
            Tag::custom("i", [format!("podcast:guid:{target}")]),
            move |tag| {
                tag.kind() == "i"
                    && tag
                        .content()
                        .and_then(|v| v.trim().strip_prefix("podcast:guid:"))
                        .is_some_and(|g| g.trim().eq_ignore_ascii_case(&target))
            },
        );
    }
    mutation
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
/// entry naming it (case-insensitively), and nothing else.
fn remove_subscription_tag(id: &str) -> ListMutation {
    let target = id.trim().to_string();
    ListMutation::remove_where(move |tag| match tag.kind() {
        "i" => tag
            .content()
            .and_then(|v| v.trim().strip_prefix("podcast:guid:"))
            .is_some_and(|g| g.trim().eq_ignore_ascii_case(&target)),
        "a" => tag
            .content()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(&target)),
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
        state.subscriptions.retain(|s| {
            !s.id()
                .is_some_and(|sid| sid.trim().eq_ignore_ascii_case(podcast_guid.trim()))
        });
        state.subscriptions.push(PodcastSubscription::from_rss(
            podcast_guid.trim().to_string(),
            podcast_id,
            feed_url.map(String::from),
        ));
    }
}

/// Pure merge of newly published `kind:30003` subscriptions with preserved
/// `kind:10054` and `kind:10333` subscriptions, retaining known session metadata
/// and optionally excluding an explicitly unsubscribed ID (case-insensitively).
fn merge_published_subscriptions(
    published_tags: &[Tag],
    known: &[PodcastSubscription],
    f4_subs: &[PodcastSubscription],
    pc20_guids: &[String],
    excluded_id: Option<&str>,
) -> Vec<PodcastSubscription> {
    let excluded_norm = excluded_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mut merged: Vec<PodcastSubscription> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_unique = |sub: PodcastSubscription| {
        let Some(raw_id) = sub.id() else {
            return;
        };
        let norm_id = raw_id.trim().to_ascii_lowercase();
        if norm_id.is_empty()
            || excluded_norm.as_deref() == Some(norm_id.as_str())
            || !seen.insert(norm_id)
        {
            return;
        }
        merged.push(sub);
    };

    for sub in parse_subscription_tags(published_tags.iter()) {
        push_unique(sub);
    }
    for sub in f4_subs {
        push_unique(sub.clone());
    }
    for guid in pc20_guids {
        push_unique(PodcastSubscription::from_rss(guid.clone(), None, None));
    }
    preserve_known_metadata(&mut merged, known);
    merged
}

/// Show the subscriptions as the published set holds them — merged with
/// non-`30003` (`kind:10054` and `kind:10333`) subscriptions so publishing a
/// `kind:30003` update never wipes cross-kind follows — keeping what memory
/// knows about each entry.
fn show_published(tags: &[Tag], excluded_id: Option<&str>) {
    let (known, f4_subs) = {
        let state = PODCAST_SUBS.peek();
        (state.subscriptions.clone(), state.f4_subscriptions.clone())
    };
    let pc20_guids = podcast_favorites::PC20_FAVORITES
        .peek()
        .doc
        .feed_guids(Pc20Medium::Podcast);
    let subscriptions =
        merge_published_subscriptions(tags, &known, &f4_subs, &pc20_guids, excluded_id);
    {
        let mut state = PODCAST_SUBS.write();
        if let Some(ex) = excluded_id {
            state.f4_subscriptions.retain(|s| {
                !s.id()
                    .is_some_and(|sid| sid.trim().eq_ignore_ascii_case(ex.trim()))
            });
        }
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
    show_published(&published.tags, None);
    // Best-effort cross-app mirror to Podcasting 2.0 `kind 10333`.
    let guid_mirror = podcast_guid.trim().to_string();
    crate::platform::spawn::spawn_forever_catch_unwind("pc20-mirror-add", async move {
        if let Err(e) = podcast_favorites::add_feed(Pc20Medium::Podcast, &guid_mirror).await {
            log::debug!("kind 10333 mirror add skipped: {e}");
        }
    });
    Ok(())
}

/// Batch-subscribe multiple RSS podcasts in a single `kind:30003` publish and
/// a single `kind:10333` cross-app mirror publish (used by OPML import).
pub async fn add_rss_subscriptions_batch(
    entries: &[(String, Option<u64>, Option<String>)],
) -> Result<Vec<String>, String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut pending: Vec<(String, Option<u64>, Option<String>)> = Vec::new();
    for (guid, podcast_id, feed_url) in entries {
        let trimmed = guid.trim();
        if trimmed.is_empty()
            || is_subscribed(trimmed)
            || !seen.insert(trimmed.to_ascii_lowercase())
        {
            continue;
        }
        pending.push((trimmed.to_string(), *podcast_id, feed_url.clone()));
    }
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let guids: Vec<String> = pending.iter().map(|(g, _, _)| g.clone()).collect();
    let published = publish_change(add_rss_subscription_tags_batch(&guids)).await?;
    for (guid, podcast_id, feed_url) in &pending {
        remember_rss(guid, *podcast_id, feed_url.as_deref());
    }
    show_published(&published.tags, None);
    // Single best-effort cross-app mirror publish to Podcasting 2.0 `kind 10333`.
    let mirror_guids = guids.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("pc20-mirror-add-batch", async move {
        if let Err(e) = podcast_favorites::add_feeds(Pc20Medium::Podcast, &mirror_guids).await {
            log::debug!("kind 10333 batch mirror add skipped: {e}");
        }
    });
    Ok(guids)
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
    show_published(&published.tags, None);
    Ok(())
}

pub async fn remove_subscription(id: &str) -> Result<(), String> {
    log::info!("Removing subscription: {}", id);
    let trimmed = id.trim();
    let was_rss = PODCAST_SUBS
        .peek()
        .subscriptions
        .iter()
        .any(|s| {
            s.podcast_guid
                .as_deref()
                .is_some_and(|g| g.trim().eq_ignore_ascii_case(trimmed))
        });
    let published = publish_change(remove_subscription_tag(trimmed)).await?;
    show_published(&published.tags, Some(trimmed));
    if was_rss {
        let guid_mirror = trimmed.to_string();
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
/// (with `get_podcast_by_url`'s internal `https`/`http` retry + `add_feed_by_url`),
/// falling back to direct RSS feed parsing to obtain a GUID/feed identity when
/// unlisted, then publishes ONE batched `kind:30003` + ONE `kind:10333` update.
pub async fn import_opml_feeds(feeds: &[OpmlFeed]) -> OpmlImportReport {
    let mut report = OpmlImportReport::default();
    let has_signer = nostr_client::has_signer();
    type PendingOpmlBatchEntry = (String, Option<u64>, String, String, Option<String>);
    let mut pending_batch: Vec<PendingOpmlBatchEntry> = Vec::new();
    let mut batch_seen_guids: HashSet<String> = HashSet::new();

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
        let guid_norm = guid.trim().to_ascii_lowercase();

        if is_subscribed(&guid) || !batch_seen_guids.insert(guid_norm) {
            report.already_subscribed += 1;
            continue;
        }

        pending_batch.push((
            guid,
            resolved_id,
            url.to_string(),
            resolved_title,
            resolved_image,
        ));
    }

    if pending_batch.is_empty() {
        return report;
    }

    if has_signer {
        let batch_entries: Vec<(String, Option<u64>, Option<String>)> = pending_batch
            .iter()
            .map(|(guid, id, url, _, _)| (guid.clone(), *id, Some(url.clone())))
            .collect();
        match add_rss_subscriptions_batch(&batch_entries).await {
            Ok(_) => {
                for (guid, _, url, title, image) in &pending_batch {
                    update_subscription_metadata(
                        guid,
                        Some(title),
                        image.as_deref(),
                        Some(url),
                    );
                }
                report.subscribed += pending_batch.len();
            }
            Err(e) => {
                for (_, _, _, title, _) in pending_batch {
                    report.failed.push((title, e.clone()));
                }
            }
        }
    } else {
        // Signed-out local session subscriptions (usable with OPML/RSS).
        let mut state = PODCAST_SUBS.write();
        for (guid, resolved_id, url, title, image) in pending_batch {
            let mut sub = PodcastSubscription::from_rss(guid, resolved_id, Some(url));
            sub.title = Some(title);
            sub.image = image;
            state.subscriptions.push(sub);
            report.subscribed += 1;
        }
    }
    report
}

/// Update in-memory metadata (title/image/feed_url) for a subscribed podcast so
/// OPML export and Android Auto always have real show metadata.
pub fn update_subscription_metadata(
    id: &str,
    title: Option<&str>,
    image: Option<&str>,
    feed_url: Option<&str>,
) {
    let mut changed = false;
    let snapshot = {
        let mut state = PODCAST_SUBS.write();
        if let Some(sub) = state
            .subscriptions
            .iter_mut()
            .find(|s| s.id().is_some_and(|sid| sid.eq_ignore_ascii_case(id)))
        {
            if let Some(t) = title.filter(|t| !t.is_empty())
                && sub.title.as_deref() != Some(t)
            {
                sub.title = Some(t.to_string());
                changed = true;
            }
            if let Some(img) = image.filter(|i| !i.is_empty())
                && sub.image.as_deref() != Some(img)
            {
                sub.image = Some(img.to_string());
                changed = true;
            }
            if let Some(u) = feed_url.filter(|u| !u.is_empty())
                && sub.feed_url.as_deref() != Some(u)
            {
                sub.feed_url = Some(u.to_string());
                changed = true;
            }
        }
        changed.then(|| state.subscriptions.clone())
    };
    if let Some(snapshot) = snapshot {
        mirror_subscriptions_browse_cache(&snapshot);
    }
}

/// Hydrate resolved Podcast Index feed metadata (`podcast_id`, `title`, `image`,
/// `feed_url`) into `PODCAST_SUBS` (and native SQLite `show_cache`) without
/// triggering unnecessary reactive updates when nothing changed.
pub fn cache_resolved_rss_feeds(
    feeds_by_guid: &std::collections::HashMap<String, crate::services::podcast_index::PodcastFeed>,
) {
    if feeds_by_guid.is_empty() {
        return;
    }
    #[cfg(feature = "native")]
    let mut changed_subs: Vec<PodcastSubscription> = Vec::new();
    let snapshot = {
        let existing = PODCAST_SUBS.peek();
        let any_update = existing.subscriptions.iter().any(|sub| {
            let Some(guid) = sub.podcast_guid.as_deref() else {
                return false;
            };
            let Some(feed) = feeds_by_guid
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(guid))
                .map(|(_, f)| f)
            else {
                return false;
            };
            (sub.podcast_id != Some(feed.id) && feed.id != 0)
                || (!feed.url.trim().is_empty() && sub.feed_url.as_deref() != Some(feed.url.trim()))
                || (!feed.title.trim().is_empty()
                    && sub.title.as_deref() != Some(feed.title.trim()))
                || (feed.get_image().is_some() && sub.image.as_deref() != feed.get_image())
        });
        drop(existing);
        if !any_update {
            return;
        }
        let mut state = PODCAST_SUBS.write();
        for sub in &mut state.subscriptions {
            let Some(guid) = sub.podcast_guid.as_deref() else {
                continue;
            };
            let Some(feed) = feeds_by_guid
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(guid))
                .map(|(_, f)| f)
            else {
                continue;
            };
            let mut sub_changed = false;
            if feed.id != 0 && sub.podcast_id != Some(feed.id) {
                sub.podcast_id = Some(feed.id);
                sub_changed = true;
            }
            let url = feed.url.trim();
            if !url.is_empty() && sub.feed_url.as_deref() != Some(url) {
                sub.feed_url = Some(url.to_string());
                sub_changed = true;
            }
            let title = feed.title.trim();
            if !title.is_empty() && sub.title.as_deref() != Some(title) {
                sub.title = Some(title.to_string());
                sub_changed = true;
            }
            if let Some(img) = feed.get_image().filter(|i| !i.is_empty())
                && sub.image.as_deref() != Some(img)
            {
                sub.image = Some(img.to_string());
                sub_changed = true;
            }
            #[cfg(feature = "native")]
            if sub_changed {
                changed_subs.push(sub.clone());
            }
            #[cfg(not(feature = "native"))]
            let _ = sub_changed;
        }
        state.subscriptions.clone()
    };
    mirror_subscriptions_browse_cache(&snapshot);

    // Persist resolved RSS feed metadata into native SQLite `show_cache` so
    // offline startup and native background library sync immediately have
    // `feed_url`, `podcast_id`, `title`, and `image`.
    #[cfg(feature = "native")]
    if !changed_subs.is_empty() {
        crate::platform::spawn::spawn_detached(async move {
            let existing = crate::stores::downloads::db::get_shows()
                .await
                .unwrap_or_default();
            for sub in changed_subs {
                let Some(feed_url) = sub.feed_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
                    continue;
                };
                let norm = crate::stores::downloads::identity::normalize_feed_url(feed_url);
                let show_key = format!("rss:{norm}");
                let prev = existing
                    .iter()
                    .find(|(entry, _)| {
                        entry.show_key == show_key
                            || entry.feed_url.as_deref().is_some_and(|u| {
                                crate::stores::downloads::identity::normalize_feed_url(u) == norm
                            })
                    })
                    .map(|(entry, _)| entry.clone());
                let entry = crate::stores::downloads::model::ShowCacheEntry {
                    show_key: prev
                        .as_ref()
                        .map(|p| p.show_key.clone())
                        .unwrap_or(show_key),
                    title: sub
                        .title
                        .clone()
                        .or_else(|| prev.as_ref().and_then(|p| p.title.clone())),
                    image: sub
                        .image
                        .clone()
                        .or_else(|| prev.as_ref().and_then(|p| p.image.clone())),
                    feed_url: Some(feed_url.to_string()),
                    auto_download: prev.as_ref().is_some_and(|p| p.auto_download),
                    last_synced_at: prev.as_ref().and_then(|p| p.last_synced_at),
                    last_episode_date: prev.as_ref().and_then(|p| p.last_episode_date),
                };
                if let Ok(sub_json) = serde_json::to_string(&sub) {
                    let _ = crate::stores::downloads::db::upsert_show(&entry, Some(&sub_json)).await;
                }
            }
        });
    }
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
    let target = id.trim();
    PODCAST_SUBS
        .read()
        .subscriptions
        .iter()
        .any(|s| s.id().is_some_and(|sid| sid.trim().eq_ignore_ascii_case(target)))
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

    #[test]
    fn parse_subscription_tags_accepts_extra_tag_elements_and_filters_empty_hints() {
        let tags = vec![
            Tag::custom(
                "i",
                [
                    format!("podcast:guid:{GUID}"),
                    "https://example.com/feed.xml".to_string(),
                    "extra".to_string(),
                ],
            ),
            Tag::custom(
                "a",
                [
                    COORD.to_string(),
                    "".to_string(),
                    "marker".to_string(),
                ],
            ),
        ];
        let subs = parse_subscription_tags(tags.iter());
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].podcast_guid.as_deref(), Some(GUID));
        assert_eq!(subs[1].nostr_coordinate.as_deref(), Some(COORD));
        assert_eq!(subs[1].relay_hint, None);
    }

    #[test]
    fn show_cache_hydration_never_matches_none_feed_urls_and_matches_sub_json_guid() {
        use crate::stores::downloads::model::ShowCacheEntry;

        let unrelated_none_url = (
            ShowCacheEntry {
                show_key: "nostr:30078:deadbeef:other".to_string(),
                title: Some("Wrong Show".to_string()),
                image: Some("https://wrong.example/art.jpg".to_string()),
                feed_url: None,
                ..Default::default()
            },
            None,
        );

        let mut cached_rss_sub = PodcastSubscription::from_rss(
            GUID.to_uppercase(),
            Some(9911),
            Some("https://feeds.example.com/show.xml".to_string()),
        );
        cached_rss_sub.title = Some("Real Show".to_string());
        let rss_row = (
            ShowCacheEntry {
                show_key: "rss:https://feeds.example.com/show.xml".to_string(),
                title: Some("Real Show".to_string()),
                image: Some("https://feeds.example.com/art.png".to_string()),
                feed_url: Some("https://feeds.example.com/show.xml".to_string()),
                ..Default::default()
            },
            Some(serde_json::to_string(&cached_rss_sub).unwrap()),
        );

        let mut subs = vec![
            PodcastSubscription::from_rss(GUID.to_lowercase(), None, None),
            PodcastSubscription::from_rss("unmatched-guid".to_string(), None, None),
        ];

        hydrate_subscriptions_from_show_cache(&mut subs, &[unrelated_none_url, rss_row]);

        // Matched via `sub_json` podcast_guid (case-insensitive) even though
        // `show_key` is `rss:<feed_url>` and incoming `feed_url` was `None`.
        assert_eq!(subs[0].podcast_id, Some(9911));
        assert_eq!(
            subs[0].feed_url.as_deref(),
            Some("https://feeds.example.com/show.xml")
        );
        assert_eq!(subs[0].title.as_deref(), Some("Real Show"));
        assert_eq!(
            subs[0].image.as_deref(),
            Some("https://feeds.example.com/art.png")
        );

        // Unmatched subscription must NOT pick up `unrelated_none_url` via `None == None`.
        assert_eq!(subs[1].title, None);
        assert_eq!(subs[1].image, None);
        assert_eq!(subs[1].feed_url, None);
    }

    #[test]
    fn merge_published_preserves_f4_and_pc20_subscriptions_and_honors_removal() {
        let tags = preview_mutation(None, &add_rss_subscription_tag(GUID), Some(D_TAG));
        let f4 = vec![PodcastSubscription::from_nostr(
            "10154:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:".to_string(),
            None,
        )];
        let pc20 = vec!["PC20-ONLY-GUID".to_string(), GUID.to_uppercase()];
        let mut known_guid = PodcastSubscription::from_rss(GUID.to_uppercase(), Some(42), None);
        known_guid.title = Some("Show Title".to_string());

        let merged = merge_published_subscriptions(&tags, &[known_guid], &f4, &pc20, None);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].title.as_deref(), Some("Show Title"));
        assert!(merged.iter().any(|s| s.id().as_deref() == Some("PC20-ONLY-GUID")));
        assert!(merged.iter().any(|s| s.nostr_coordinate.as_deref().is_some_and(|c| c.starts_with("10154:"))));

        // Explicit removal filters case-insensitively across all sources.
        let after_remove = merge_published_subscriptions(
            &tags,
            &merged,
            &f4,
            &pc20,
            Some("pc20-only-guid"),
        );
        assert_eq!(after_remove.len(), 2);
        assert!(!after_remove.iter().any(|s| s.id().is_some_and(|id| id.eq_ignore_ascii_case("pc20-only-guid"))));
    }

    #[test]
    fn batch_rss_mutation_deduplicates_case_insensitively() {
        let guids = vec![
            "abc-123".to_string(),
            "ABC-123".to_string(),
            "def-456".to_string(),
        ];
        let tags = preview_mutation(None, &add_rss_subscription_tags_batch(&guids), Some(D_TAG));
        let subs = parse_subscription_tags(tags.iter());
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].podcast_guid.as_deref(), Some("abc-123"));
        assert_eq!(subs[1].podcast_guid.as_deref(), Some("def-456"));

        // Case-insensitive removal matches uppercase variants too.
        let removed = preview_mutation(Some(&event(&tags)), &remove_subscription_tag("ABC-123"), Some(D_TAG));
        let remaining = parse_subscription_tags(removed.iter());
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].podcast_guid.as_deref(), Some("def-456"));
    }

    fn event(tags: &[Tag]) -> nostr::event::Event {
        EventBuilder::new(Kind::from(LIST_KIND), "")
            .tags(tags.to_vec())
            .finalize(&nostr::key::Keys::generate())
            .unwrap()
    }
}
