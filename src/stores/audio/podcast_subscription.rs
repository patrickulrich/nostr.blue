//! The set is one addressable event: the first subscription creates it, and
//! every change after that is a delta on its newest verified version
//! (`replaceable_publish::publish_verified_replaceable`), never a rebuild
//! from the list in memory — so a subscription added on another device
//! survives an edit made here.

use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation, Published};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, FromBech32, Kind, Tag};

use serde::{Deserialize, Serialize};

const LIST_KIND: u16 = 30003;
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
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(LIST_KIND))
        .identifier(D_TAG)
        .limit(1);
    nostr_client::ensure_relays_ready(&client).await;
    let subscriptions = match nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            // A replaceable event: when relays disagree, the newest version wins.
            if let Some(event) = events.into_iter().max_by_key(|event| event.created_at) {
                log::info!("Found podcast subscriptions event: {}", event.id);
                parse_subscription_tags(event.tags.iter())
            } else {
                log::info!("No podcast subscriptions found on Nostr");
                Vec::new()
            }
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
    {
        let mut state = PODCAST_SUBS.write();
        state.subscriptions = subscriptions.clone();
        state.loading = false;
        state.loaded = true;
    }
    #[cfg(feature = "mobile_platform")]
    {
        if let Ok(subs_json) = serde_json::to_string(&subscriptions) {
            let _ = crate::platform::android_media::save_browse_cache("subscriptions", &subs_json);
        }
    }
    Ok(subscriptions)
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
    #[cfg(feature = "mobile_platform")]
    {
        if let Ok(subs_json) = serde_json::to_string(&subscriptions) {
            let _ = crate::platform::android_media::save_browse_cache("subscriptions", &subs_json);
        }
    }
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
    let published = publish_change(remove_subscription_tag(id)).await?;
    show_published(&published.tags);
    Ok(())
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

#[allow(dead_code)]
pub fn is_loaded() -> bool {
    PODCAST_SUBS.read().loaded
}

#[allow(dead_code)]
pub fn get_error() -> Option<String> {
    PODCAST_SUBS.read().error.clone()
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
