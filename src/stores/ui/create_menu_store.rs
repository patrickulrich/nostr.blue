//! Global Create Menu store and context-aware route resolver.
//!
//! Stores the user's primary 6-slot double-arc create menu, curated `More`
//! sub-menu, and context-aware keystone preference inside the unified
//! encrypted NIP-78 `UserPrefsBlob` (`nostr.blue/prefs`).
//!
//! Action lists are persisted as forward-compatible string IDs so that:
//! - unknown IDs written by newer versions survive deserialization and save
//!   round-trips without breaking `UserPrefsBlob`, and
//! - actions belonging to Cargo features disabled in a lean or Play Store build
//!   are hidden only at render time and never erased on cross-device sync.

use crate::routes::{Route, Section};
use crate::stores::auth_store;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Number of primary quick-create slots in the 4 + 3 double arc (slot 7 is `More`).
pub const PRIMARY_CREATE_SLOTS: usize = 6;

/// Index of the inner-center keystone slot (directly above the `+` button).
pub const KEYSTONE_SLOT_INDEX: usize = 5;

/// Schema version for `CreateMenuPreferencesData`.
pub const CREATE_MENU_SCHEMA_VERSION: u32 = 1;

/// All creatable Nostr content actions supported by the global `+` launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CreateAction {
    // ── Social-first primary defaults ───────────────────────────────────
    Note,
    Photo,
    Story,
    Vert,
    Voice,
    Poll,
    // ── Curated More sub-menu defaults ──────────────────────────────────
    Article,
    Video,
    Live,
    Nest,
    Event,
    Recipe,
    Wiki,
    Workout,
    ZapGoal,
    Pin,
    MusicTrack,
    Topic,
    CodeRepo,
    Product,
    Radio,
    PodcastEpisode,
    // ── Additional opt-in creators (available in Menu Editor) ───────────
    Publication,
    PinBoard,
    MusicPlaylist,
    CodeSnippet,
    P2pOrder,
    GameListing,
    ChessGame,
    Community,
    Channel,
    Badge,
    Pack,
    Nip,
    List,
    Attestation,
    Place,
    Highlight,
    Group,
    Site,
    WebBookmark,
    DirectMessage,
    MarmotGroup,
}

impl CreateAction {
    /// Every action in canonical declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Note,
        Self::Photo,
        Self::Story,
        Self::Vert,
        Self::Voice,
        Self::Poll,
        Self::Article,
        Self::Video,
        Self::Live,
        Self::Nest,
        Self::Event,
        Self::Recipe,
        Self::Wiki,
        Self::Workout,
        Self::ZapGoal,
        Self::Pin,
        Self::MusicTrack,
        Self::Topic,
        Self::CodeRepo,
        Self::Product,
        Self::Radio,
        Self::PodcastEpisode,
        Self::Publication,
        Self::PinBoard,
        Self::MusicPlaylist,
        Self::CodeSnippet,
        Self::P2pOrder,
        Self::GameListing,
        Self::ChessGame,
        Self::Community,
        Self::Channel,
        Self::Badge,
        Self::Pack,
        Self::Nip,
        Self::List,
        Self::Attestation,
        Self::Place,
        Self::Highlight,
        Self::Group,
        Self::Site,
        Self::WebBookmark,
        Self::DirectMessage,
        Self::MarmotGroup,
    ];

    /// Stable wire/storage identifier (snake_case).
    pub const fn id(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Photo => "photo",
            Self::Story => "story",
            Self::Vert => "vert",
            Self::Voice => "voice",
            Self::Poll => "poll",
            Self::Article => "article",
            Self::Video => "video",
            Self::Live => "live",
            Self::Nest => "nest",
            Self::Event => "event",
            Self::Recipe => "recipe",
            Self::Wiki => "wiki",
            Self::Workout => "workout",
            Self::ZapGoal => "zap_goal",
            Self::Pin => "pin",
            Self::MusicTrack => "music_track",
            Self::Topic => "topic",
            Self::CodeRepo => "code_repo",
            Self::Product => "product",
            Self::Radio => "radio",
            Self::PodcastEpisode => "podcast_episode",
            Self::Publication => "publication",
            Self::PinBoard => "pin_board",
            Self::MusicPlaylist => "music_playlist",
            Self::CodeSnippet => "code_snippet",
            Self::P2pOrder => "p2p_order",
            Self::GameListing => "game_listing",
            Self::ChessGame => "chess_game",
            Self::Community => "community",
            Self::Channel => "channel",
            Self::Badge => "badge",
            Self::Pack => "pack",
            Self::Nip => "nip",
            Self::List => "list",
            Self::Attestation => "attestation",
            Self::Place => "place",
            Self::Highlight => "highlight",
            Self::Group => "group",
            Self::Site => "site",
            Self::WebBookmark => "web_bookmark",
            Self::DirectMessage => "direct_message",
            Self::MarmotGroup => "marmot_group",
        }
    }

    /// Parse a wire identifier back into a known action.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "note" => Some(Self::Note),
            "photo" => Some(Self::Photo),
            "story" => Some(Self::Story),
            "vert" | "short" => Some(Self::Vert),
            "voice" => Some(Self::Voice),
            "poll" => Some(Self::Poll),
            "article" => Some(Self::Article),
            "video" => Some(Self::Video),
            "live" | "livestream" => Some(Self::Live),
            "nest" => Some(Self::Nest),
            "event" | "calendar" => Some(Self::Event),
            "recipe" => Some(Self::Recipe),
            "wiki" => Some(Self::Wiki),
            "workout" => Some(Self::Workout),
            "zap_goal" | "zapgoal" => Some(Self::ZapGoal),
            "pin" => Some(Self::Pin),
            "music_track" | "track" => Some(Self::MusicTrack),
            "topic" => Some(Self::Topic),
            "code_repo" | "code" => Some(Self::CodeRepo),
            "product" | "shop_product" => Some(Self::Product),
            "radio" => Some(Self::Radio),
            "podcast_episode" | "podcast" | "episode" => Some(Self::PodcastEpisode),
            "publication" => Some(Self::Publication),
            "pin_board" | "pinboard" => Some(Self::PinBoard),
            "music_playlist" | "playlist" => Some(Self::MusicPlaylist),
            "code_snippet" | "snippet" => Some(Self::CodeSnippet),
            "p2p_order" | "mostro_order" => Some(Self::P2pOrder),
            "game_listing" | "game" => Some(Self::GameListing),
            "chess_game" | "chess" => Some(Self::ChessGame),
            "community" => Some(Self::Community),
            "channel" | "chat" => Some(Self::Channel),
            "badge" => Some(Self::Badge),
            "pack" => Some(Self::Pack),
            "nip" => Some(Self::Nip),
            "list" => Some(Self::List),
            "attestation" => Some(Self::Attestation),
            "place" => Some(Self::Place),
            "highlight" => Some(Self::Highlight),
            "group" => Some(Self::Group),
            "site" | "nsite" | "napplet" => Some(Self::Site),
            "web_bookmark" | "webbookmark" => Some(Self::WebBookmark),
            "direct_message" | "dm" | "message" => Some(Self::DirectMessage),
            "marmot_group" | "marmot" | "mls" => Some(Self::MarmotGroup),
            _ => None,
        }
    }

    /// Short display label used on orbs and sub-menu tiles.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Photo => "Photo",
            Self::Story => "Story",
            Self::Vert => "Vert",
            Self::Voice => "Voice",
            Self::Poll => "Poll",
            Self::Article => "Article",
            Self::Video => "Video",
            Self::Live => "Live",
            Self::Nest => "Nest",
            Self::Event => "Event",
            Self::Recipe => "Recipe",
            Self::Wiki => "Wiki",
            Self::Workout => "Workout",
            Self::ZapGoal => "Zap Goal",
            Self::Pin => "Pin",
            Self::MusicTrack => "Track",
            Self::Topic => "Topic",
            Self::CodeRepo => "Repo",
            Self::Product => "Product",
            Self::Radio => "Radio",
            Self::PodcastEpisode => "Episode",
            Self::Publication => "Series",
            Self::PinBoard => "Pinboard",
            Self::MusicPlaylist => "Playlist",
            Self::CodeSnippet => "Snippet",
            Self::P2pOrder => "P2P",
            Self::GameListing => "Game",
            Self::ChessGame => "Chess",
            Self::Community => "Community",
            Self::Channel => "Channel",
            Self::Badge => "Badge",
            Self::Pack => "Pack",
            Self::Nip => "NIP",
            Self::List => "List",
            Self::Attestation => "Attest",
            Self::Place => "Place",
            Self::Highlight => "Highlight",
            Self::Group => "Group",
            Self::Site => "Site",
            Self::WebBookmark => "Web Link",
            Self::DirectMessage => "Message",
            Self::MarmotGroup => "Marmot",
        }
    }

    /// Descriptive accessible label for screen readers and tooltips.
    pub const fn aria_label(self) -> &'static str {
        match self {
            Self::Note => "Create Note",
            Self::Photo => "Share Photo",
            Self::Story => "Create Story",
            Self::Vert => "Create Vert Video",
            Self::Voice => "Record Voice Message",
            Self::Poll => "Create Poll",
            Self::Article => "Write Article",
            Self::Video => "Upload Landscape Video",
            Self::Live => "Start Livestream",
            Self::Nest => "Start Audio Nest",
            Self::Event => "Create Calendar Event",
            Self::Recipe => "Share Recipe",
            Self::Wiki => "Write Wiki Page",
            Self::Workout => "Log Workout",
            Self::ZapGoal => "Create Zap Goal",
            Self::Pin => "Add Pin",
            Self::MusicTrack => "Publish Music Track",
            Self::Topic => "Create Topic Post",
            Self::CodeRepo => "Create Code Repository",
            Self::Product => "List Marketplace Product",
            Self::Radio => "Add Radio Station",
            Self::PodcastEpisode => "Publish Podcast Episode",
            Self::Publication => "Create Publication",
            Self::PinBoard => "Create Pinboard",
            Self::MusicPlaylist => "Create Music Playlist",
            Self::CodeSnippet => "Share Code Snippet",
            Self::P2pOrder => "Create P2P Order",
            Self::GameListing => "Submit Nostr Game",
            Self::ChessGame => "Start Chess Game",
            Self::Community => "Create Community",
            Self::Channel => "Create Public Channel",
            Self::Badge => "Create Badge",
            Self::Pack => "Create Starter Pack",
            Self::Nip => "Draft Custom NIP",
            Self::List => "Create List",
            Self::Attestation => "Create Attestation",
            Self::Place => "Add Place",
            Self::Highlight => "Create Highlight",
            Self::Group => "Create Group",
            Self::Site => "Publish Site or Napplet",
            Self::WebBookmark => "Save Web Bookmark",
            Self::DirectMessage => "New Direct Message",
            Self::MarmotGroup => "New Encrypted Marmot Chat",
        }
    }

    /// Theme-tinted icon accent class (works across light and dark modes).
    pub const fn accent_class(self) -> &'static str {
        match self {
            Self::Note => "text-blue-500",
            Self::Photo => "text-pink-500",
            Self::Story => "text-purple-500",
            Self::Vert => "text-orange-500",
            Self::Voice => "text-amber-500",
            Self::Poll => "text-emerald-500",
            Self::Article => "text-sky-500",
            Self::Video => "text-red-500",
            Self::Live => "text-rose-500",
            Self::Nest => "text-violet-500",
            Self::Event => "text-cyan-500",
            Self::Recipe => "text-lime-600 dark:text-lime-400",
            Self::Wiki => "text-indigo-500",
            Self::Workout => "text-teal-500",
            Self::ZapGoal => "text-yellow-500",
            Self::Pin => "text-amber-500",
            Self::MusicTrack => "text-fuchsia-500",
            Self::Topic => "text-orange-500",
            Self::CodeRepo => "text-slate-600 dark:text-slate-300",
            Self::Product => "text-pink-500",
            Self::Radio => "text-teal-500",
            Self::PodcastEpisode => "text-indigo-500",
            Self::Publication => "text-indigo-500",
            Self::PinBoard => "text-amber-500",
            Self::MusicPlaylist => "text-fuchsia-500",
            Self::CodeSnippet => "text-slate-600 dark:text-slate-300",
            Self::P2pOrder => "text-amber-500",
            Self::GameListing => "text-violet-500",
            Self::ChessGame => "text-stone-600 dark:text-stone-300",
            Self::Community => "text-sky-500",
            Self::Channel => "text-blue-500",
            Self::Badge => "text-yellow-500",
            Self::Pack => "text-purple-500",
            Self::Nip => "text-indigo-500",
            Self::List => "text-sky-500",
            Self::Attestation => "text-emerald-500",
            Self::Place => "text-teal-500",
            Self::Highlight => "text-amber-500",
            Self::Group => "text-indigo-500",
            Self::Site => "text-cyan-500",
            Self::WebBookmark => "text-cyan-500",
            Self::DirectMessage => "text-blue-500",
            Self::MarmotGroup => "text-emerald-500",
        }
    }

    /// Soft tinted icon badge background used in customizer rows.
    pub const fn badge_bg_class(self) -> &'static str {
        match self {
            Self::Note => "bg-blue-500/12",
            Self::Photo => "bg-pink-500/12",
            Self::Story => "bg-purple-500/12",
            Self::Vert => "bg-orange-500/12",
            Self::Voice => "bg-amber-500/12",
            Self::Poll => "bg-emerald-500/12",
            Self::Article => "bg-sky-500/12",
            Self::Video => "bg-red-500/12",
            Self::Live => "bg-rose-500/12",
            Self::Nest => "bg-violet-500/12",
            Self::Event => "bg-cyan-500/12",
            Self::Recipe => "bg-lime-500/12",
            Self::Wiki => "bg-indigo-500/12",
            Self::Workout => "bg-teal-500/12",
            Self::ZapGoal => "bg-yellow-500/12",
            Self::Pin => "bg-amber-500/12",
            Self::MusicTrack => "bg-fuchsia-500/12",
            Self::Topic => "bg-orange-500/12",
            Self::CodeRepo => "bg-slate-500/12",
            Self::Product => "bg-pink-500/12",
            Self::Radio => "bg-teal-500/12",
            Self::PodcastEpisode => "bg-indigo-500/12",
            Self::Publication => "bg-indigo-500/12",
            Self::PinBoard => "bg-amber-500/12",
            Self::MusicPlaylist => "bg-fuchsia-500/12",
            Self::CodeSnippet => "bg-slate-500/12",
            Self::P2pOrder => "bg-amber-500/12",
            Self::GameListing => "bg-violet-500/12",
            Self::ChessGame => "bg-stone-500/12",
            Self::Community => "bg-sky-500/12",
            Self::Channel => "bg-blue-500/12",
            Self::Badge => "bg-yellow-500/12",
            Self::Pack => "bg-purple-500/12",
            Self::Nip => "bg-indigo-500/12",
            Self::List => "bg-sky-500/12",
            Self::Attestation => "bg-emerald-500/12",
            Self::Place => "bg-teal-500/12",
            Self::Highlight => "bg-amber-500/12",
            Self::Group => "bg-indigo-500/12",
            Self::Site => "bg-cyan-500/12",
            Self::WebBookmark => "bg-cyan-500/12",
            Self::DirectMessage => "bg-blue-500/12",
            Self::MarmotGroup => "bg-emerald-500/12",
        }
    }

    /// Whether this action is compiled into the current feature set.
    // Under lean-core (`--no-default-features --features web`), every `cfg!(feature = ...)`
    // arm expands to `false`, triggering clippy's `match_like_matches_macro`.
    #[allow(clippy::match_like_matches_macro)]
    pub const fn is_available(self) -> bool {
        match self {
            Self::Nest => cfg!(feature = "nests"),
            Self::CodeRepo | Self::CodeSnippet => cfg!(feature = "code_hosting"),
            Self::Product => cfg!(feature = "marketplace"),
            Self::P2pOrder => cfg!(feature = "mostro"),
            Self::ChessGame => cfg!(feature = "chess"),
            Self::PodcastEpisode => cfg!(feature = "podcasts"),
            Self::Place => cfg!(feature = "places"),
            _ => true,
        }
    }

    /// All actions available in the current build.
    pub fn available() -> Vec<Self> {
        Self::ALL
            .iter()
            .copied()
            .filter(|a| a.is_available())
            .collect()
    }

    /// Target route when the user activates this action.
    pub fn target_route(self) -> Option<Route> {
        match self {
            Self::Note => Some(Route::NoteNew { quote: None }),
            Self::Photo => Some(Route::PhotoNew {}),
            Self::Story => Some(Route::StoryNew {}),
            Self::Vert => Some(Route::VideoNewPortrait {}),
            Self::Voice => Some(Route::VoiceMessageNew {}),
            Self::Poll => Some(Route::PollNew {}),
            Self::Article => Some(Route::ArticleNew { edit: None }),
            Self::Video => Some(Route::VideoNewLandscape {}),
            Self::Live => Some(Route::LiveStreamNew {}),
            #[cfg(feature = "nests")]
            Self::Nest => Some(Route::NestCreate { naddr: None }),
            #[cfg(not(feature = "nests"))]
            Self::Nest => None,
            Self::Event => Some(Route::CalendarEventNew {
                edit_naddr: None,
                g: None,
                date: None,
                time: None,
                duplicate: None,
            }),
            Self::Recipe => Some(Route::RecipeNew {}),
            Self::Wiki => Some(Route::WikiNew {
                edit: None,
                fork: None,
                topic: None,
            }),
            Self::Workout => Some(Route::WorkoutNew {}),
            Self::ZapGoal => Some(Route::ZapGoalsNew {}),
            Self::Pin => Some(Route::PinNew {}),
            Self::MusicTrack => Some(Route::MusicTrackNew {}),
            Self::Topic => Some(Route::TopicNewPost {}),
            #[cfg(feature = "code_hosting")]
            Self::CodeRepo => Some(Route::CodeNew {}),
            #[cfg(not(feature = "code_hosting"))]
            Self::CodeRepo => None,
            #[cfg(feature = "marketplace")]
            Self::Product => Some(Route::ShopProductNew {}),
            #[cfg(not(feature = "marketplace"))]
            Self::Product => None,
            Self::Radio => Some(Route::RadioStationNew { edit_naddr: None }),
            #[cfg(feature = "podcasts")]
            Self::PodcastEpisode => Some(Route::PodcastEpisodeNew {}),
            #[cfg(not(feature = "podcasts"))]
            Self::PodcastEpisode => None,
            Self::Publication => Some(Route::PublicationNew { edit: None }),
            Self::PinBoard => Some(Route::PinBoardNew {}),
            Self::MusicPlaylist => Some(Route::MusicPlaylistNew {}),
            #[cfg(feature = "code_hosting")]
            Self::CodeSnippet => Some(Route::CodeSnippetNew {}),
            #[cfg(not(feature = "code_hosting"))]
            Self::CodeSnippet => None,
            #[cfg(feature = "mostro")]
            Self::P2pOrder => Some(Route::MostroCreateOrder {
                relist: None,
                currency: None,
            }),
            #[cfg(not(feature = "mostro"))]
            Self::P2pOrder => None,
            Self::GameListing => Some(Route::GameSubmit {}),
            #[cfg(feature = "chess")]
            Self::ChessGame => Some(Route::ChessGameNew {}),
            #[cfg(not(feature = "chess"))]
            Self::ChessGame => None,
            Self::Community => Some(Route::CommunityNew { naddr: None }),
            Self::Channel => Some(Route::ChatNew {}),
            Self::Badge => Some(Route::BadgeNew { edit: None }),
            Self::Pack => Some(Route::PackNew {}),
            Self::Nip => Some(Route::NipNew { edit: None }),
            Self::List => Some(Route::Lists {}),
            Self::Attestation => Some(Route::Attestations { author: None }),
            #[cfg(feature = "places")]
            Self::Place => Some(Route::PlacesHome {}),
            #[cfg(not(feature = "places"))]
            Self::Place => None,
            Self::Highlight => Some(Route::HighlightNew {
                url: None,
                quote: None,
                source_addr: None,
                source_event: None,
            }),
            Self::Group => Some(Route::GroupNew {
                relay: None,
                parent: None,
            }),
            Self::Site => Some(Route::SiteNew {}),
            Self::WebBookmark => Some(Route::WebBookmarks {}),
            Self::DirectMessage => Some(Route::DMs {}),
            Self::MarmotGroup => Some(Route::MarmotNew {}),
        }
    }

    /// Optional one-shot modal/panel intent for actions hosted inside a hub
    /// route rather than a dedicated composer route.
    pub const fn modal_intent(
        self,
    ) -> Option<crate::stores::ui::back_navigation::CreateModalIntent> {
        use crate::stores::ui::back_navigation::CreateModalIntent;
        match self {
            Self::List => Some(CreateModalIntent::List),
            Self::Place => Some(CreateModalIntent::Place),
            Self::Attestation => Some(CreateModalIntent::Attestation),
            Self::WebBookmark => Some(CreateModalIntent::WebBookmark),
            Self::DirectMessage => Some(CreateModalIntent::DirectMessage),
            _ => None,
        }
    }
}

/// Default Social-First 6 primary quick-create actions.
pub const DEFAULT_PRIMARY_ACTIONS: [CreateAction; PRIMARY_CREATE_SLOTS] = [
    CreateAction::Note,
    CreateAction::Photo,
    CreateAction::Story,
    CreateAction::Vert,
    CreateAction::Voice,
    CreateAction::Poll,
];

/// Default curated `More` sub-menu actions.
pub const DEFAULT_MORE_ACTIONS: &[CreateAction] = &[
    CreateAction::Article,
    CreateAction::Video,
    CreateAction::Live,
    CreateAction::Nest,
    CreateAction::Event,
    CreateAction::Recipe,
    CreateAction::Wiki,
    CreateAction::Workout,
    CreateAction::ZapGoal,
    CreateAction::Pin,
    CreateAction::MusicTrack,
    CreateAction::Topic,
    CreateAction::CodeRepo,
    CreateAction::Product,
    CreateAction::Radio,
    CreateAction::PodcastEpisode,
];

fn default_primary_ids() -> Vec<String> {
    DEFAULT_PRIMARY_ACTIONS
        .iter()
        .map(|a| a.id().to_string())
        .collect()
}

fn default_more_ids() -> Vec<String> {
    DEFAULT_MORE_ACTIONS
        .iter()
        .map(|a| a.id().to_string())
        .collect()
}

fn default_true() -> bool {
    true
}

fn default_version() -> u32 {
    CREATE_MENU_SCHEMA_VERSION
}

/// Persisted user configuration for the global `+` create launcher.
///
/// Embedded inside `UserPrefsBlob` (`nostr.blue/prefs`) with `#[serde(default)]`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateMenuPreferencesData {
    /// Ordered IDs for the 6 primary arc slots (indices 0..4 = outer arch,
    /// index 4 = inner-left, index 5 = inner-center keystone).
    #[serde(default = "default_primary_ids")]
    pub primary: Vec<String>,
    /// Ordered IDs shown inside the `More` sub-menu.
    #[serde(default = "default_more_ids")]
    pub more: Vec<String>,
    /// When true, the inner-center keystone slot adapts to the active section
    /// (or highlights an already-present primary orb in place).
    #[serde(default = "default_true")]
    pub context_aware: bool,
    /// Schema version.
    #[serde(default = "default_version")]
    pub version: u32,
}

impl Default for CreateMenuPreferencesData {
    fn default() -> Self {
        Self {
            primary: default_primary_ids(),
            more: default_more_ids(),
            context_aware: true,
            version: CREATE_MENU_SCHEMA_VERSION,
        }
    }
}

impl CreateMenuPreferencesData {
    /// Resolve the user's configured 6 available primary actions, preserving
    /// order and backfilling with defaults if fewer than 6 are available in
    /// this build.
    pub fn resolved_primary(&self) -> [CreateAction; PRIMARY_CREATE_SLOTS] {
        let mut out = Vec::with_capacity(PRIMARY_CREATE_SLOTS);
        for raw in &self.primary {
            if let Some(action) = CreateAction::from_id(raw)
                && action.is_available()
                && !out.contains(&action)
            {
                out.push(action);
                if out.len() == PRIMARY_CREATE_SLOTS {
                    break;
                }
            }
        }
        for fallback in DEFAULT_PRIMARY_ACTIONS {
            if out.len() == PRIMARY_CREATE_SLOTS {
                break;
            }
            if fallback.is_available() && !out.contains(&fallback) {
                out.push(fallback);
            }
        }
        [out[0], out[1], out[2], out[3], out[4], out[5]]
    }

    /// Resolve the user's configured `More` sub-menu actions available in this
    /// build, excluding anything already in `primary`.
    pub fn resolved_more(&self, primary: &[CreateAction]) -> Vec<CreateAction> {
        let mut out = Vec::new();
        for raw in &self.more {
            if let Some(action) = CreateAction::from_id(raw)
                && action.is_available()
                && !primary.contains(&action)
                && !out.contains(&action)
            {
                out.push(action);
            }
        }
        out
    }

    /// Build a new preference value from edited UI lists while preserving any
    /// unknown or compile-disabled IDs from `previous` so lean/Play Store
    /// builds never erase cross-device customizations.
    pub fn from_edited_preserving_unavailable(
        previous: &Self,
        edited_primary: &[CreateAction],
        edited_more: &[CreateAction],
        context_aware: bool,
    ) -> Self {
        let mut primary: Vec<String> = edited_primary
            .iter()
            .take(PRIMARY_CREATE_SLOTS)
            .map(|a| a.id().to_string())
            .collect();
        let mut more: Vec<String> = edited_more.iter().map(|a| a.id().to_string()).collect();

        // Carry forward any IDs from `previous` that aren't compiled/known here.
        let is_unavailable = |raw: &str| match CreateAction::from_id(raw) {
            Some(action) => !action.is_available(),
            None => true,
        };
        for raw in &previous.primary {
            if is_unavailable(raw) && !primary.iter().any(|p| p == raw) {
                primary.push(raw.clone());
            }
        }
        for raw in &previous.more {
            if is_unavailable(raw)
                && !primary.iter().any(|p| p == raw)
                && !more.iter().any(|m| m == raw)
            {
                more.push(raw.clone());
            }
        }

        Self {
            primary,
            more,
            context_aware,
            version: CREATE_MENU_SCHEMA_VERSION,
        }
    }
}

/// Resolved render-ready menu for the current route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveCreateMenu {
    /// 6 primary slots (`0..4` = outer arch, `4` = inner-left, `5` = keystone).
    pub primary: [CreateAction; PRIMARY_CREATE_SLOTS],
    /// Curated `More` sub-menu actions (starts with any displaced slot #6).
    pub more: Vec<CreateAction>,
    /// The action highlighted as the current section's native creator, if any.
    pub context_highlight: Option<CreateAction>,
    /// Whether the keystone slot was dynamically swapped for this section.
    pub keystone_swapped: bool,
}

/// Map the currently open route to its native create action, if any.
pub fn context_action_for_route(route: &Route) -> Option<CreateAction> {
    // Route-specific refinements before falling back to section-level mapping.
    let candidate = match route {
        Route::VideosVerts {} | Route::VideoNewPortrait {} => Some(CreateAction::Vert),
        Route::Videos {} | Route::VideoDetail { .. } | Route::VideoNewLandscape {} => {
            Some(CreateAction::Video)
        }
        Route::MusicPlaylists {} | Route::MusicPlaylistDetail { .. } | Route::MusicPlaylistNew {} => {
            Some(CreateAction::MusicPlaylist)
        }
        #[cfg(feature = "code_hosting")]
        Route::CodeSnippets {} | Route::CodeSnippetDetail { .. } | Route::CodeSnippetNew {} => {
            Some(CreateAction::CodeSnippet)
        }
        Route::PinBoardsHome {} | Route::PinBoardNew {} | Route::PinBoardEdit { .. } => {
            Some(CreateAction::PinBoard)
        }
        Route::UserPins {} | Route::PinBoardDetail { .. } | Route::PinNew {} => {
            Some(CreateAction::Pin)
        }
        _ => match route.section() {
            Section::Photos => Some(CreateAction::Photo),
            Section::VoiceMessages => Some(CreateAction::Voice),
            Section::Polls => Some(CreateAction::Poll),
            Section::Articles => Some(CreateAction::Article),
            Section::Publications => Some(CreateAction::Publication),
            Section::Videos => Some(CreateAction::Video),
            Section::VideosLive => Some(CreateAction::Live),
            Section::Nests => Some(CreateAction::Nest),
            Section::Calendar | Section::Events => Some(CreateAction::Event),
            Section::Recipes => Some(CreateAction::Recipe),
            Section::Wiki => Some(CreateAction::Wiki),
            Section::Workouts => Some(CreateAction::Workout),
            Section::ZapGoals => Some(CreateAction::ZapGoal),
            Section::PinBoards => Some(CreateAction::Pin),
            Section::Music => Some(CreateAction::MusicTrack),
            Section::Radio => Some(CreateAction::Radio),
            Section::Podcast => Some(CreateAction::PodcastEpisode),
            Section::Topics => Some(CreateAction::Topic),
            Section::Code => Some(CreateAction::CodeRepo),
            Section::Shop => Some(CreateAction::Product),
            Section::Mostro => Some(CreateAction::P2pOrder),
            Section::Games => Some(CreateAction::GameListing),
            Section::Chess => Some(CreateAction::ChessGame),
            Section::Communities => Some(CreateAction::Community),
            Section::Chats => Some(CreateAction::Channel),
            Section::Groups => Some(CreateAction::Group),
            Section::Badges => Some(CreateAction::Badge),
            Section::Packs => Some(CreateAction::Pack),
            Section::Nips => Some(CreateAction::Nip),
            Section::Lists => Some(CreateAction::List),
            Section::Attestations => Some(CreateAction::Attestation),
            Section::Places => Some(CreateAction::Place),
            Section::Highlights => Some(CreateAction::Highlight),
            Section::Sites => Some(CreateAction::Site),
            Section::WebBookmarks => Some(CreateAction::WebBookmark),
            Section::DMs => Some(CreateAction::DirectMessage),
            Section::Marmot => Some(CreateAction::MarmotGroup),
            Section::Home
            | Section::Explore
            | Section::Maps
            | Section::Trending
            | Section::Citations
            | Section::Standalone
            | Section::Bookmarks
            | Section::Dvm
            | Section::AIChat
            | Section::WalletHub
            | Section::Blossom
            | Section::Faith
            | Section::Settings
            | Section::Relays
            | Section::Weather => None,
        },
    };
    candidate.filter(|a| a.is_available())
}

/// Compute the effective 6 primary orbs + `More` sub-menu for `current_route`.
///
/// Muscle-memory rule:
/// - If the route's context action is already one of the 6 primary orbs, it is
///   highlighted in place without rearranging any slots.
/// - Otherwise (when `context_aware` is enabled), the context action occupies
///   the inner-center keystone slot (`index 5`), and the displaced 6th action
///   floats to the top of `More` so nothing is ever lost.
pub fn resolve_effective_menu(
    prefs: &CreateMenuPreferencesData,
    current_route: &Route,
) -> EffectiveCreateMenu {
    let mut primary = prefs.resolved_primary();
    let mut context_highlight = None;
    let mut keystone_swapped = false;
    let mut displaced = None;

    if prefs.context_aware
        && let Some(ctx_action) = context_action_for_route(current_route)
    {
        if primary.contains(&ctx_action) {
            context_highlight = Some(ctx_action);
        } else {
            displaced = Some(primary[KEYSTONE_SLOT_INDEX]);
            primary[KEYSTONE_SLOT_INDEX] = ctx_action;
            context_highlight = Some(ctx_action);
            keystone_swapped = true;
        }
    }

    let mut more = Vec::new();
    if let Some(d) = displaced
        && !primary.contains(&d)
    {
        more.push(d);
    }
    for action in prefs.resolved_more(&primary) {
        if !more.contains(&action) {
            more.push(action);
        }
    }

    EffectiveCreateMenu {
        primary,
        more,
        context_highlight,
        keystone_swapped,
    }
}

/// Global reactive state for the user's `+` create menu preferences.
pub static CREATE_MENU_PREFS: GlobalSignal<CreateMenuPreferencesData> =
    Signal::global(CreateMenuPreferencesData::default);

/// Optimistically update local state + pubkey-scoped cache, then enqueue
/// encrypted NIP-78 sync when authenticated (never blocks on relay connect).
pub async fn save_create_menu_preferences(prefs: CreateMenuPreferencesData) {
    *CREATE_MENU_PREFS.write() = prefs;
    crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
    if auth_store::is_authenticated() {
        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    }
}

/// Toggle only the `context_aware` keystone preference and sync.
pub async fn set_context_aware(enabled: bool) {
    let mut next = CREATE_MENU_PREFS.peek().clone();
    next.context_aware = enabled;
    save_create_menu_preferences(next).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_create_actions_round_trip_ids_uniquely() {
        let mut seen = std::collections::HashSet::new();
        for &action in CreateAction::ALL {
            assert!(
                seen.insert(action.id()),
                "duplicate CreateAction id: {}",
                action.id()
            );
            assert_eq!(CreateAction::from_id(action.id()), Some(action));
            if action.is_available() {
                let route = action
                    .target_route()
                    .unwrap_or_else(|| panic!("available action {:?} must resolve to a Route", action));
                if let Some(intent) = action.modal_intent() {
                    assert!(
                        crate::stores::ui::back_navigation::intent_matches_route(intent, &route),
                        "modal intent {:?} for action {:?} must match its target route {:?}",
                        intent,
                        action,
                        route
                    );
                } else {
                    assert!(
                        route.is_composer(),
                        "available action {:?} without a modal_intent() must target a composer route (got {:?})",
                        action,
                        route
                    );
                }
            }
        }
    }

    #[test]
    fn social_first_defaults_on_home_leave_slots_untouched() {
        let prefs = CreateMenuPreferencesData::default();
        let eff = resolve_effective_menu(&prefs, &Route::Home { list: String::new() });
        assert_eq!(eff.primary, DEFAULT_PRIMARY_ACTIONS);
        assert_eq!(eff.context_highlight, None);
        assert!(!eff.keystone_swapped);
        assert!(eff.more.contains(&CreateAction::Article));
        assert!(eff.more.contains(&CreateAction::Video));
        assert!(eff.more.contains(&CreateAction::Live));
    }

    #[test]
    fn specialty_section_swaps_keystone_and_preserves_displaced_in_more() {
        let prefs = CreateMenuPreferencesData::default();
        let eff = resolve_effective_menu(&prefs, &Route::RecipesHome {});
        assert_eq!(eff.primary[KEYSTONE_SLOT_INDEX], CreateAction::Recipe);
        assert_eq!(eff.context_highlight, Some(CreateAction::Recipe));
        assert!(eff.keystone_swapped);
        // Displaced slot #6 (Poll) floats to the front of More.
        assert_eq!(eff.more.first().copied(), Some(CreateAction::Poll));
        // Recipe is not duplicated in More.
        assert!(!eff.more.contains(&CreateAction::Recipe));
    }

    #[test]
    fn existing_primary_section_highlights_in_place_without_swap() {
        let prefs = CreateMenuPreferencesData::default();
        let eff = resolve_effective_menu(&prefs, &Route::Photos {});
        assert_eq!(eff.primary, DEFAULT_PRIMARY_ACTIONS);
        assert_eq!(eff.context_highlight, Some(CreateAction::Photo));
        assert!(!eff.keystone_swapped);
    }

    #[test]
    fn context_aware_disabled_keeps_static_order() {
        let prefs = CreateMenuPreferencesData {
            context_aware: false,
            ..Default::default()
        };
        let eff = resolve_effective_menu(&prefs, &Route::RecipesHome {});
        assert_eq!(eff.primary, DEFAULT_PRIMARY_ACTIONS);
        assert_eq!(eff.context_highlight, None);
        assert!(!eff.keystone_swapped);
    }

    #[test]
    fn unknown_and_disabled_ids_survive_edit_round_trip() {
        let previous = CreateMenuPreferencesData {
            primary: vec![
                "note".into(),
                "future_kind_99999".into(),
                "photo".into(),
                "story".into(),
                "vert".into(),
                "voice".into(),
                "poll".into(),
            ],
            more: vec!["article".into(), "another_future_action".into()],
            context_aware: true,
            version: 1,
        };
        let edited = CreateMenuPreferencesData::from_edited_preserving_unavailable(
            &previous,
            &DEFAULT_PRIMARY_ACTIONS,
            &[CreateAction::Article, CreateAction::Video],
            true,
        );
        assert!(edited.primary.iter().any(|s| s == "future_kind_99999"));
        assert!(edited.more.iter().any(|s| s == "another_future_action"));
    }
}
