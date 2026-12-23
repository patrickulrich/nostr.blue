use crate::components::icons::{
    BookOpenIcon, CalendarIcon, CameraIcon, FileTextIcon, GlobeIcon, HeartIcon, LayersIcon,
    MessageCircleIcon, RadioIcon, UsersIcon, VideoIcon, ZapIcon,
};
use crate::stores::packs_store::StarterPack;
use crate::stores::stories_store::StoryGroup;
use crate::utils::article_meta::get_identifier;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::event::{Event as NostrEvent, EventId};
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, PartialEq, Debug, Eq, Hash)]
pub enum MediaSubTab {
    Photos,
    Videos,
    Verts,
}

#[derive(Clone, PartialEq, Debug, Eq, Hash)]
pub enum ZapSubTab {
    Sent,
    Received,
}

#[derive(Clone, PartialEq, Debug, Eq, Hash)]
pub enum ProfileTab {
    Posts,
    Replies,
    Mutual,
    Articles,
    Events,
    Media(MediaSubTab),
    Likes,
    Zaps(ZapSubTab),
    Sites,
    Packs,
    Relays,
}

#[derive(Clone, Debug)]
pub struct TabData {
    pub events: Rc<Vec<NostrEvent>>,
    /// Reaction timestamps keyed by liked event ID so the Likes tab preserves
    /// newest-like-first order across DB warm, relay merge, and pagination.
    pub reaction_times: HashMap<EventId, u64>,
    pub oldest_timestamp: Option<u64>,
    pub has_more: bool,
    pub loaded: bool,
}

#[derive(Clone, Debug)]
pub struct LoadOutcome {
    pub events: Vec<NostrEvent>,
    /// Populated by the Likes loaders so callers keep `liked_at` ordering.
    pub reaction_times: HashMap<EventId, u64>,
    pub oldest_cursor: Option<u64>,
    pub relay_count: usize,
    /// `Some(true)` when the raw page was shorter than the page limit: the
    /// relays have nothing older. Tabs that exclude events from their pages
    /// (Photos, Verts) set it, so an all-story page does not end the tab;
    /// `None` keeps the progress-based rule (`appended > 0`).
    pub reached_end: Option<bool>,
}

/// Author's published relay and media-server configuration (NIP-65 `10002`,
/// NIP-17 DM `10050`, and BUD-03 / NIP-B7 Blossom `10063`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileRelaysData {
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub dm: Vec<String>,
    pub blossom: Vec<String>,
    pub loaded: bool,
}

/// Author's curated NIP-51 / Kind-39089 Follow Packs and public Kind-30000 People Lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfilePacksData {
    pub packs: Vec<StarterPack>,
    pub lists: Vec<NostrEvent>,
    pub loaded: bool,
}

/// Single shared 24h author-stories state consumed by both the Living Hero
/// Avatar `StoryRing` and the Media → Photos Story Frames strip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileStoriesState {
    pub group: Option<StoryGroup>,
    pub loaded: bool,
}

impl Default for TabData {
    fn default() -> Self {
        Self {
            events: Rc::new(Vec::new()),
            reaction_times: HashMap::new(),
            oldest_timestamp: None,
            has_more: true,
            loaded: false,
        }
    }
}

pub fn default_tab_data_map() -> HashMap<ProfileTab, TabData> {
    let mut map = HashMap::new();
    map.insert(ProfileTab::Posts, TabData::default());
    map.insert(ProfileTab::Replies, TabData::default());
    map.insert(ProfileTab::Mutual, TabData::default());
    map.insert(ProfileTab::Articles, TabData::default());
    map.insert(ProfileTab::Events, TabData::default());
    map.insert(ProfileTab::Media(MediaSubTab::Photos), TabData::default());
    map.insert(ProfileTab::Media(MediaSubTab::Videos), TabData::default());
    map.insert(ProfileTab::Media(MediaSubTab::Verts), TabData::default());
    map.insert(ProfileTab::Likes, TabData::default());
    map.insert(ProfileTab::Zaps(ZapSubTab::Sent), TabData::default());
    map.insert(ProfileTab::Zaps(ZapSubTab::Received), TabData::default());
    map.insert(ProfileTab::Sites, TabData::default());
    map.insert(ProfileTab::Packs, TabData::default());
    map.insert(ProfileTab::Relays, TabData::default());
    map
}

pub fn dedupe_articles_by_address(articles: Vec<NostrEvent>) -> Vec<NostrEvent> {
    let mut address_map: HashMap<String, NostrEvent> = HashMap::new();
    for article in articles {
        let identifier =
            get_identifier(&article).unwrap_or_else(|| format!("id-{}", article.id.to_hex()));
        let address = format!(
            "{}:{}:{}",
            article.kind.as_u16(),
            article.pubkey.to_hex(),
            identifier,
        );
        address_map
            .entry(address)
            .and_modify(|existing| {
                // NIP-23 / NIP-33: newest addressable revision is strictly
                // highest `created_at` (edits preserve `published_at`).
                if article.created_at > existing.created_at {
                    *existing = article.clone();
                }
            })
            .or_insert(article);
    }
    address_map.into_values().collect()
}

pub fn get_display_name(metadata: &nostr::nips::nip01::Metadata, pubkey: &str) -> String {
    crate::stores::profiles::display_name_or_name(metadata)
        .unwrap_or_else(|| format_npub_short(pubkey))
}

pub fn get_username(metadata: &nostr::nips::nip01::Metadata, pubkey: &str) -> String {
    metadata
        .name
        .as_ref()
        .filter(|n| !n.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| format_npub_short(pubkey))
}

pub fn get_avatar_initial(metadata: &nostr::nips::nip01::Metadata) -> String {
    crate::stores::profiles::display_name_or_name(metadata)
        .and_then(|n| n.chars().next())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

pub fn strip_https(url: &str) -> String {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .trim_end_matches('/')
        .to_string()
}

pub fn get_empty_state_message(tab: &ProfileTab) -> &'static str {
    match tab {
        ProfileTab::Posts => "No posts yet",
        ProfileTab::Replies => "No replies yet",
        ProfileTab::Mutual => "No direct conversations between you two yet",
        ProfileTab::Articles => "No articles yet",
        ProfileTab::Events => "No events or calendars yet",
        ProfileTab::Media(MediaSubTab::Photos) => "No photos yet",
        ProfileTab::Media(MediaSubTab::Videos) => "No videos yet",
        ProfileTab::Media(MediaSubTab::Verts) => "No verts yet",
        ProfileTab::Likes => "No likes yet",
        ProfileTab::Zaps(ZapSubTab::Sent) => "No zaps sent yet",
        ProfileTab::Zaps(ZapSubTab::Received) => "No zaps received yet",
        ProfileTab::Sites => "No published sites or napplets yet",
        ProfileTab::Packs => "No follow packs or public lists yet",
        ProfileTab::Relays => "No published relays or Blossom servers found",
    }
}

pub fn render_empty_state_icon(tab: &ProfileTab) -> Element {
    let cls = "w-7 h-7 text-muted-foreground".to_string();
    match tab {
        ProfileTab::Posts => rsx! { FileTextIcon { class: cls } },
        ProfileTab::Replies => rsx! { MessageCircleIcon { class: cls } },
        ProfileTab::Mutual => rsx! { UsersIcon { class: cls } },
        ProfileTab::Articles => rsx! { BookOpenIcon { class: cls } },
        ProfileTab::Events => rsx! { CalendarIcon { class: cls } },
        ProfileTab::Media(MediaSubTab::Photos) => rsx! { CameraIcon { class: cls } },
        ProfileTab::Media(MediaSubTab::Videos) | ProfileTab::Media(MediaSubTab::Verts) => {
            rsx! { VideoIcon { class: cls } }
        }
        ProfileTab::Likes => rsx! { HeartIcon { class: cls } },
        ProfileTab::Zaps(_) => rsx! { ZapIcon { class: cls } },
        ProfileTab::Sites => rsx! { GlobeIcon { class: cls } },
        ProfileTab::Packs => rsx! { LayersIcon { class: cls } },
        ProfileTab::Relays => rsx! { RadioIcon { class: cls } },
    }
}
