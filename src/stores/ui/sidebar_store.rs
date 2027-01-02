use crate::platform::storage;
use crate::routes::Route;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::{auth_store, nostr_client};
/// NIP-78: Sidebar Preferences Storage
/// Stores user's sidebar layout preferences on Nostr relays using kind 30078 events
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, FromBech32, Kind};

use serde::{Deserialize, Serialize};
use std::time::Duration;
/// State for NIP-78 data loading operations
pub use nostrblue_core::prefs_types::Nip78LoadState;
/// All customizable sidebar navigation items
/// Auth-required items will be filtered at render time when user is logged out
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarItem {
    Home,
    Explore,
    Articles,
    Music,
    Photos,
    Videos,
    Live,
    Verts,
    Notifications,
    Messages,
    #[serde(alias = "mls")]
    Marmot,
    Bookmarks,
    Profile,
    Settings,
    VoiceMessages,
    Polls,
    Workouts,
    WebBookmarks,
    Podcasts,
    Radio,
    #[serde(
        alias = "wallet",
        alias = "cashu",
        alias = "scruple_wallet",
        alias = "bch_wallet",
        alias = "spark_wallet"
    )]
    WalletHub,
    Mostro,
    Communities,
    Topics,
    Events,
    Calendar,
    Recipes,
    PinBoards,
    Trending,
    Nips,
    Badges,
    Attestations,
    Citations,
    Code,
    Lists,
    Packs,
    Chats,
    Dvm,
    Wiki,
    Groups,
    Publications,
    Shop,
    Blossom,
    Sites,
    #[serde(alias = "bible", alias = "quran")]
    Faith,
    Highlights,
    AIChat,
    Nests,
    Weather,
    Games,
    Places,
    #[serde(alias = "deflock")]
    Maps,
}
/// Directory category for the frosted All-Apps launcher & mobile drawer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppDirectoryGroup {
    MediaAndLive,
    CommunityAndReading,
    ToolsMoneyAndLife,
}

impl AppDirectoryGroup {
    pub const ALL: &'static [Self] = &[
        Self::MediaAndLive,
        Self::CommunityAndReading,
        Self::ToolsMoneyAndLife,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::MediaAndLive => "Media & Live",
            Self::CommunityAndReading => "Community & Reading",
            Self::ToolsMoneyAndLife => "Tools, Money & Life",
        }
    }
}

impl SidebarItem {
    /// Stable wire ID matching `SidebarItem` serde snake_case names.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Explore => "explore",
            Self::Articles => "articles",
            Self::Music => "music",
            Self::Photos => "photos",
            Self::Videos => "videos",
            Self::Live => "live",
            Self::Verts => "verts",
            Self::Notifications => "notifications",
            Self::Messages => "messages",
            Self::Marmot => "marmot",
            Self::Bookmarks => "bookmarks",
            Self::Profile => "profile",
            Self::Settings => "settings",
            Self::VoiceMessages => "voice_messages",
            Self::Polls => "polls",
            Self::Workouts => "workouts",
            Self::WebBookmarks => "web_bookmarks",
            Self::Podcasts => "podcasts",
            Self::Radio => "radio",
            Self::WalletHub => "wallet_hub",
            Self::Mostro => "mostro",
            Self::Communities => "communities",
            Self::Topics => "topics",
            Self::Events => "events",
            Self::Calendar => "calendar",
            Self::Recipes => "recipes",
            Self::PinBoards => "pin_boards",
            Self::Trending => "trending",
            Self::Nips => "nips",
            Self::Badges => "badges",
            Self::Attestations => "attestations",
            Self::Citations => "citations",
            Self::Code => "code",
            Self::Lists => "lists",
            Self::Packs => "packs",
            Self::Chats => "chats",
            Self::Dvm => "dvm",
            Self::Wiki => "wiki",
            Self::Groups => "groups",
            Self::Publications => "publications",
            Self::Shop => "shop",
            Self::Blossom => "blossom",
            Self::Sites => "sites",
            Self::Faith => "faith",
            Self::Highlights => "highlights",
            Self::AIChat => "ai_chat",
            Self::Nests => "nests",
            Self::Weather => "weather",
            Self::Games => "games",
            Self::Places => "places",
            Self::Maps => "maps",
        }
    }

    /// Parse a wire ID (including legacy aliases) into a `SidebarItem`.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "home" => Some(Self::Home),
            "explore" => Some(Self::Explore),
            "articles" => Some(Self::Articles),
            "music" => Some(Self::Music),
            "photos" => Some(Self::Photos),
            "videos" => Some(Self::Videos),
            "live" => Some(Self::Live),
            "verts" => Some(Self::Verts),
            "notifications" => Some(Self::Notifications),
            "messages" => Some(Self::Messages),
            "marmot" | "mls" => Some(Self::Marmot),
            "bookmarks" => Some(Self::Bookmarks),
            "profile" => Some(Self::Profile),
            "settings" => Some(Self::Settings),
            "voice_messages" => Some(Self::VoiceMessages),
            "polls" => Some(Self::Polls),
            "workouts" => Some(Self::Workouts),
            "web_bookmarks" => Some(Self::WebBookmarks),
            "podcasts" => Some(Self::Podcasts),
            "radio" => Some(Self::Radio),
            "wallet_hub"
            | "wallet"
            | "cashu"
            | "scruple_wallet"
            | "scruple"
            | "bch_wallet"
            | "bch"
            | "bitcoincash"
            | "spark_wallet"
            | "spark" => Some(Self::WalletHub),
            "mostro" => Some(Self::Mostro),
            "communities" => Some(Self::Communities),
            "topics" => Some(Self::Topics),
            "events" => Some(Self::Events),
            "calendar" => Some(Self::Calendar),
            "recipes" => Some(Self::Recipes),
            "pin_boards" | "pinboards" => Some(Self::PinBoards),
            "trending" => Some(Self::Trending),
            "nips" => Some(Self::Nips),
            "badges" => Some(Self::Badges),
            "attestations" => Some(Self::Attestations),
            "citations" => Some(Self::Citations),
            "code" => Some(Self::Code),
            "lists" => Some(Self::Lists),
            "packs" => Some(Self::Packs),
            "chats" => Some(Self::Chats),
            "dvm" => Some(Self::Dvm),
            "wiki" => Some(Self::Wiki),
            "groups" => Some(Self::Groups),
            "publications" => Some(Self::Publications),
            "shop" => Some(Self::Shop),
            "blossom" => Some(Self::Blossom),
            "sites" | "nsite" | "nsites" | "napplets" => Some(Self::Sites),
            "faith" | "bible" | "quran" => Some(Self::Faith),
            "highlights" => Some(Self::Highlights),
            "ai_chat" | "a_i_chat" => Some(Self::AIChat),
            "nests" => Some(Self::Nests),
            "weather" => Some(Self::Weather),
            "games" => Some(Self::Games),
            "places" => Some(Self::Places),
            "maps" | "deflock" => Some(Self::Maps),
            _ => None,
        }
    }

    /// Theme-tinted icon accent class for orb badges in Fast Pass & All Apps.
    pub const fn accent_class(self) -> &'static str {
        match self {
            Self::Home | Self::Explore | Self::AIChat | Self::Chats => "text-blue-500",
            Self::Photos | Self::Shop => "text-pink-500",
            Self::Verts | Self::Topics | Self::WalletHub | Self::Trending => "text-orange-500",
            Self::Videos => "text-red-500",
            Self::Live => "text-rose-500",
            Self::Nests => "text-violet-500",
            Self::Music => "text-fuchsia-500",
            Self::Podcasts | Self::Packs | Self::Highlights => "text-purple-500",
            Self::VoiceMessages | Self::PinBoards | Self::Mostro | Self::Blossom => "text-amber-500",
            Self::Radio | Self::Workouts => "text-teal-500",
            Self::Articles | Self::Communities | Self::Groups | Self::Maps | Self::Weather => "text-sky-500",
            Self::Polls | Self::Marmot => "text-emerald-500",
            Self::Recipes => "text-lime-600 dark:text-lime-400",
            Self::Calendar | Self::Events | Self::Places | Self::Sites | Self::WebBookmarks => "text-cyan-500",
            Self::Wiki
            | Self::Publications
            | Self::Citations
            | Self::Nips
            | Self::Attestations
            | Self::Faith => "text-indigo-500",
            Self::Badges | Self::Bookmarks | Self::Lists => "text-yellow-500",
            Self::Code | Self::Games => "text-slate-600 dark:text-slate-300",
            Self::Notifications => "text-red-500",
            Self::Messages => "text-blue-500",
            _ => "text-foreground",
        }
    }

    /// Directory category for the All-Apps launcher & mobile drawer.
    pub const fn directory_group(self) -> Option<AppDirectoryGroup> {
        match self {
            Self::Photos
            | Self::Verts
            | Self::Videos
            | Self::Live
            | Self::Nests
            | Self::Music
            | Self::VoiceMessages
            | Self::Podcasts
            | Self::Radio => Some(AppDirectoryGroup::MediaAndLive),
            Self::Articles
            | Self::Publications
            | Self::Citations
            | Self::Nips
            | Self::Polls
            | Self::Recipes
            | Self::Calendar
            | Self::Events
            | Self::Wiki
            | Self::PinBoards
            | Self::Communities
            | Self::Groups
            | Self::Topics
            | Self::Chats
            | Self::Marmot
            | Self::Lists
            | Self::Packs
            | Self::Bookmarks
            | Self::WebBookmarks
            | Self::Highlights
            | Self::Badges
            | Self::Attestations => Some(AppDirectoryGroup::CommunityAndReading),
            Self::Explore
            | Self::Trending
            | Self::WalletHub
            | Self::Mostro
            | Self::Shop
            | Self::Code
            | Self::AIChat
            | Self::Workouts
            | Self::Faith
            | Self::Maps
            | Self::Places
            | Self::Weather
            | Self::Games
            | Self::Sites
            | Self::Blossom => Some(AppDirectoryGroup::ToolsMoneyAndLife),
            Self::Home
            | Self::Notifications
            | Self::Messages
            | Self::Profile
            | Self::Settings
            | Self::Dvm => None,
        }
    }

    /// All sidebar items in canonical declaration order.
    pub const ALL: &[Self] = &[
        Self::Home,
        Self::Explore,
        Self::Articles,
        Self::Music,
        Self::Photos,
        Self::Videos,
        Self::Live,
        Self::Verts,
        Self::Notifications,
        Self::Messages,
        Self::Marmot,
        Self::Bookmarks,
        Self::Profile,
        Self::Settings,
        Self::VoiceMessages,
        Self::Polls,
        Self::Workouts,
        Self::WebBookmarks,
        Self::Podcasts,
        Self::Radio,
        Self::WalletHub,
        Self::Mostro,
        Self::Communities,
        Self::Topics,
        Self::Events,
        Self::Calendar,
        Self::Recipes,
        Self::PinBoards,
        Self::Trending,
        Self::Nips,
        Self::Badges,
        Self::Attestations,
        Self::Citations,
        Self::Code,
        Self::Lists,
        Self::Packs,
        Self::Chats,
        Self::Dvm,
        Self::Wiki,
        Self::Groups,
        Self::Publications,
        Self::Shop,
        Self::Blossom,
        Self::Sites,
        Self::Faith,
        Self::Highlights,
        Self::AIChat,
        Self::Nests,
        Self::Weather,
        Self::Games,
        Self::Places,
        Self::Maps,
    ];

    /// Iterate over every `SidebarItem` variant in declaration order.
    pub fn iter() -> impl Iterator<Item = Self> {
        Self::ALL.iter().copied()
    }

    /// Returns true if this item requires authentication
    pub fn requires_auth(&self) -> bool {
        match self {
            SidebarItem::Photos
                | SidebarItem::Videos
                | SidebarItem::Live
                | SidebarItem::Profile
                | SidebarItem::Notifications
                | SidebarItem::Messages
                | SidebarItem::Marmot
                | SidebarItem::Bookmarks
                | SidebarItem::Settings
                | SidebarItem::VoiceMessages
            | SidebarItem::Polls
            | SidebarItem::Workouts
                | SidebarItem::Lists
                | SidebarItem::Badges
             | SidebarItem::Blossom
             | SidebarItem::AIChat
             | SidebarItem::Groups
             | SidebarItem::Nests => true,
            #[cfg(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            ))]
            SidebarItem::WalletHub => true,
            _ => false,
        }
    }
    /// Whether this item's vertical is enabled at compile time via Cargo features.
    pub fn is_feature_enabled(&self) -> bool {
        match self {
            SidebarItem::WalletHub => cfg!(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            )),
            SidebarItem::Mostro => cfg!(feature = "mostro"),
            SidebarItem::Code => cfg!(feature = "code_hosting"),
            SidebarItem::Shop => cfg!(feature = "marketplace"),
            SidebarItem::Faith => cfg!(feature = "scripture"),
            SidebarItem::AIChat => cfg!(feature = "ai_chat"),
            SidebarItem::Weather => cfg!(feature = "weather"),
            SidebarItem::Places => cfg!(feature = "places"),
            SidebarItem::Podcasts => cfg!(feature = "podcasts"),
            SidebarItem::Nests => cfg!(feature = "nests"),
            _ => true,
        }
    }
    /// Items temporarily hidden from sidebar and customizer (or disabled via
    /// compile-time Cargo feature flags).
    pub fn is_hidden(&self) -> bool {
        !self.is_feature_enabled() || matches!(self, SidebarItem::Dvm)
    }
    /// Localized display label (reactively tracks `ACTIVE_LOCALE`).
    pub fn label(&self) -> String {
        use crate::stores::ui::i18n::tr;
        match self {
            SidebarItem::Home => tr("nav.home"),
            SidebarItem::Explore => tr("nav.explore"),
            SidebarItem::Articles => tr("nav.articles"),
            SidebarItem::Music => tr("nav.music"),
            SidebarItem::Photos => tr("nav.photos"),
            SidebarItem::Videos => tr("nav.videos"),
            SidebarItem::Live => tr("nav.live"),
            SidebarItem::Verts => tr("nav.verts"),
            SidebarItem::Notifications => tr("nav.notifications"),
            SidebarItem::Messages => tr("nav.messages"),
            SidebarItem::Marmot => tr("nav.marmot"),
            SidebarItem::Bookmarks => tr("nav.bookmarks"),
            SidebarItem::Profile => tr("nav.profile"),
            SidebarItem::Settings => tr("nav.settings"),
            SidebarItem::VoiceMessages => tr("nav.voice_messages"),
            SidebarItem::Polls => tr("nav.polls"),
            SidebarItem::Workouts => tr("nav.workouts"),
            SidebarItem::WebBookmarks => tr("nav.web_bookmarks"),
            SidebarItem::Podcasts => tr("nav.podcasts"),
            SidebarItem::Radio => tr("nav.radio"),
            #[cfg(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            ))]
            SidebarItem::WalletHub => tr("nav.wallet_hub"),
            #[cfg(not(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            )))]
            SidebarItem::WalletHub => String::new(),
            SidebarItem::Mostro => tr("nav.mostro"),
            SidebarItem::Communities => tr("nav.communities"),
            SidebarItem::Topics => tr("nav.topics"),
            SidebarItem::Events => tr("nav.events"),
            SidebarItem::Calendar => tr("nav.calendar"),
            SidebarItem::Recipes => tr("nav.recipes"),
            SidebarItem::PinBoards => tr("nav.pinboards"),
            SidebarItem::Trending => tr("nav.trending"),
            SidebarItem::Nips => tr("nav.nips"),
            SidebarItem::Badges => tr("nav.badges"),
            SidebarItem::Attestations => tr("nav.attestations"),
            SidebarItem::Citations => tr("nav.citations"),
            SidebarItem::Code => tr("nav.code"),
            SidebarItem::Lists => tr("nav.lists"),
            SidebarItem::Packs => tr("nav.packs"),
            SidebarItem::Chats => tr("nav.chats"),
            SidebarItem::Dvm => tr("nav.dvm"),
            SidebarItem::Wiki => tr("nav.wiki"),
            SidebarItem::Groups => tr("nav.groups"),
            SidebarItem::Publications => tr("nav.publications"),
            SidebarItem::Shop => tr("nav.shop"),
            SidebarItem::Blossom => tr("nav.blossom"),
            SidebarItem::Sites => tr("nav.sites"),
            SidebarItem::Faith => {
                if dioxus::core::Runtime::try_current().is_some() {
                    use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
                    let faith = SETTINGS.resolve().faith().cloned();
                    if faith.is_bible_only() {
                        tr("nav.bible")
                    } else if faith.is_quran_only() {
                        tr("nav.quran")
                    } else {
                        tr("nav.faith")
                    }
                } else {
                    tr("nav.faith")
                }
            }
            SidebarItem::Highlights => tr("nav.highlights"),
            SidebarItem::AIChat => tr("nav.ai_chat"),
            SidebarItem::Nests => tr("nav.nests"),
            SidebarItem::Weather => tr("nav.weather"),
            SidebarItem::Games => tr("nav.games"),
            SidebarItem::Places => tr("nav.places"),
            SidebarItem::Maps => tr("nav.maps"),
        }
    }
    /// Returns the Route for this sidebar item
    /// Note: Profile requires pubkey parameter, returns None if not available
    pub fn as_route(&self, pubkey: Option<&str>) -> Option<Route> {
        match self {
            SidebarItem::Home => Some(Route::Home {
                list: String::new(),
            }),
            SidebarItem::Explore => Some(Route::Explore { dvm: None }),
            SidebarItem::Articles => Some(Route::Articles {}),
            SidebarItem::Music => Some(Route::MusicHome {}),
            SidebarItem::Photos => Some(Route::Photos {}),
            SidebarItem::Videos => Some(Route::Videos {}),
            SidebarItem::Live => Some(Route::VideosLive {}),
            SidebarItem::Verts => Some(Route::VideosVerts {}),
            SidebarItem::Notifications => Some(Route::Notifications {}),
            SidebarItem::Messages => Some(Route::DMs {}),
            SidebarItem::Marmot => Some(Route::MarmotHome {}),
            SidebarItem::Bookmarks => Some(Route::Bookmarks {}),
            SidebarItem::Profile => pubkey.map(|pk| Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::profile_route_id(pk),
            }),
            SidebarItem::Settings => Some(Route::Settings {}),
            SidebarItem::VoiceMessages => Some(Route::VoiceMessages {}),
            SidebarItem::Polls => Some(Route::Polls {}),
            SidebarItem::Workouts => Some(Route::Workouts {}),
            SidebarItem::WebBookmarks => Some(Route::WebBookmarks {}),
            #[cfg(feature = "podcasts")]
            SidebarItem::Podcasts => Some(Route::PodcastHome {}),
            #[cfg(not(feature = "podcasts"))]
            SidebarItem::Podcasts => None,
            SidebarItem::Radio => Some(Route::RadioHome {}),
            #[cfg(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            ))]
            SidebarItem::WalletHub => Some(Route::WalletHub {
                asset: None,
                wallet: None,
                tab: None,
                uri: None,
            }),
            #[cfg(not(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            )))]
            SidebarItem::WalletHub => None,
            #[cfg(feature = "mostro")]
            SidebarItem::Mostro => Some(Route::MostroHome {}),
            #[cfg(not(feature = "mostro"))]
            SidebarItem::Mostro => None,
            SidebarItem::Communities => Some(Route::Communities {}),
            SidebarItem::Topics => Some(Route::TopicsHome {}),
            SidebarItem::Events => Some(Route::Events {}),
            SidebarItem::Calendar => Some(Route::Calendar {}),
            SidebarItem::Recipes => Some(Route::RecipesHome {}),
            SidebarItem::PinBoards => Some(Route::PinBoardsHome {}),
            SidebarItem::Trending => Some(Route::Trending { source: None }),
            SidebarItem::Nips => Some(Route::NipsHome {}),
            SidebarItem::Badges => Some(Route::BadgesHome {}),
            SidebarItem::Attestations => Some(Route::Attestations { author: None }),
            SidebarItem::Citations => Some(Route::CitationsHome {}),
            #[cfg(feature = "code_hosting")]
            SidebarItem::Code => Some(Route::CodeHome {}),
            #[cfg(not(feature = "code_hosting"))]
            SidebarItem::Code => None,
            SidebarItem::Lists => Some(Route::Lists {}),
            SidebarItem::Packs => Some(Route::PacksHome {}),
            SidebarItem::Chats => Some(Route::Chats {}),
            SidebarItem::Dvm => Some(Route::DVM {}),
            SidebarItem::Wiki => Some(Route::WikiHome {}),
            SidebarItem::Groups => Some(Route::Groups {}),
            SidebarItem::Publications => Some(Route::PublicationsHome {}),
            #[cfg(feature = "marketplace")]
            SidebarItem::Shop => Some(Route::ShopHome {
                query: Default::default(),
            }),
            #[cfg(not(feature = "marketplace"))]
            SidebarItem::Shop => None,
            SidebarItem::Blossom => Some(Route::BlossomPage {}),
            SidebarItem::Sites => Some(Route::SitesHome {}),
            #[cfg(feature = "scripture")]
            SidebarItem::Faith => Some(Route::FaithHome { tab: None }),
            #[cfg(not(feature = "scripture"))]
            SidebarItem::Faith => None,
            SidebarItem::Highlights => Some(Route::Highlights { source: None, tag: None }),
            #[cfg(feature = "ai_chat")]
            SidebarItem::AIChat => Some(Route::AIChat {}),
            #[cfg(not(feature = "ai_chat"))]
            SidebarItem::AIChat => None,
            #[cfg(feature = "nests")]
            SidebarItem::Nests => Some(Route::NestsHome {}),
            #[cfg(not(feature = "nests"))]
            SidebarItem::Nests => None,
            #[cfg(feature = "weather")]
            SidebarItem::Weather => Some(Route::WeatherHome {}),
            #[cfg(not(feature = "weather"))]
            SidebarItem::Weather => None,
            SidebarItem::Games => Some(Route::GamesHub {}),
            #[cfg(feature = "places")]
            SidebarItem::Places => Some(Route::PlacesHome {}),
            #[cfg(not(feature = "places"))]
            SidebarItem::Places => None,
            SidebarItem::Maps => Some(Route::Maps { query: Default::default() }),
        }
    }
}
/// NIP-78 data structure for storing sidebar preferences (v2)
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SidebarPreferencesData {
    /// Ordered list of all sidebar items (v2: all variants included)
    #[serde(alias = "active_items")]
    pub items_order: Vec<SidebarItem>,
    /// Number of items to show per page
    #[serde(alias = "main_sidebar_count", default = "default_items_per_page")]
    pub items_per_page: usize,
    /// Version for future migrations
    #[serde(default)]
    pub version: u32,
}
fn default_items_per_page() -> usize {
    DEFAULT_MAIN_SIDEBAR_SLOTS
}
impl Default for SidebarPreferencesData {
    fn default() -> Self {
        Self {
            items_order: default_sidebar_items(),
            items_per_page: DEFAULT_MAIN_SIDEBAR_SLOTS,
            version: crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION,
        }
    }
}
impl SidebarPreferencesData {
    /// Migrate legacy sidebar preferences (v1/v2, including `"wallet"` → `"cashu"`,
    /// `"bible"`/`"quran"` → `"faith"`, `"deflock"` → `"maps"`) to the latest
    /// schema version by deduplicating aliases and appending any missing visible
    /// variants.
    pub fn migrate_to_latest(mut self) -> Self {
        let latest = crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION;
        if self.version < latest {
            self.version = latest;
        }
        // Deduplicate preserving first occurrence (e.g. legacy lists carrying
        // both `"wallet"` and `"cashu"`, or `"bible"` and `"quran"`, collapse
        // cleanly into a single canonical variant).
        let mut deduped = Vec::with_capacity(self.items_order.len());
        for item in self.items_order {
            if !deduped.contains(&item) {
                deduped.push(item);
            }
        }
        self.items_order = deduped;
        // Always ensure all non-hidden variants present (handles new variants added post-v2)
        for variant in SidebarItem::iter() {
            if variant.is_hidden() {
                continue;
            }
            if !self.items_order.contains(&variant) {
                self.items_order.push(variant);
            }
        }
        // Strip any hidden items from stored preferences
        self.items_order.retain(|item| !item.is_hidden());
        // Always validate items_per_page regardless of version
        if self.items_per_page == 0 || self.items_per_page > MAX_MAIN_SIDEBAR_SLOTS {
            self.items_per_page = DEFAULT_MAIN_SIDEBAR_SLOTS;
        }
        self
    }
}
/// NIP-78 kind for arbitrary custom app data
const APP_DATA_KIND: u16 = 30078;
/// D tag identifier for sidebar preferences
const SIDEBAR_D_TAG: &str = "nostr.blue/sidebar";
/// localStorage key for caching sidebar preferences
const SIDEBAR_LOCAL_STORAGE_KEY: &str = "nostr_blue_sidebar_prefs";
/// Default main sidebar slot count for new accounts (pinned core rail).
pub const DEFAULT_MAIN_SIDEBAR_SLOTS: usize = 8;
/// Maximum items allowed in main sidebar
pub const MAX_MAIN_SIDEBAR_SLOTS: usize = 20;
/// Fast Pass quick-access slot bounds (6 or 8 buttons).
pub const MIN_FAST_PASS_SLOTS: usize = 6;
pub const MAX_FAST_PASS_SLOTS: usize = 8;
pub const DEFAULT_FAST_PASS_SLOTS: usize = 8;

/// Default Fast Pass quick-access IDs (sits below Search, above Media & Live).
pub fn default_fast_pass_ids() -> Vec<String> {
    vec![
        SidebarItem::Photos.id().to_string(),
        SidebarItem::Verts.id().to_string(),
        SidebarItem::Articles.id().to_string(),
        SidebarItem::Music.id().to_string(),
        SidebarItem::WalletHub.id().to_string(),
        SidebarItem::Nests.id().to_string(),
        SidebarItem::Recipes.id().to_string(),
        SidebarItem::AIChat.id().to_string(),
    ]
}

fn default_fast_pass_max_slots() -> usize {
    DEFAULT_FAST_PASS_SLOTS
}

/// User-customizable Fast Pass quick-access shelf (6 or 8 buttons) shown
/// directly below Search and above Media & Live in the All-Apps directory and
/// mobile drawer. Stored as forward-compatible string IDs inside
/// `UserPrefsBlob` so compile-disabled features survive cross-device saves.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FastPassPreferencesData {
    #[serde(default = "default_fast_pass_ids")]
    pub items: Vec<String>,
    #[serde(default = "default_fast_pass_max_slots")]
    pub max_slots: usize,
}

impl Default for FastPassPreferencesData {
    fn default() -> Self {
        Self {
            items: default_fast_pass_ids(),
            max_slots: DEFAULT_FAST_PASS_SLOTS,
        }
    }
}

/// Resolved Fast Pass quick-access button — either a built-in app or a
/// user-pinned NIP-5A site / NIP-5D napplet (`"nsite:<kind>:<pubkey>:<d_or_id>"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FastPassEntry {
    BuiltIn(SidebarItem),
    Nsite(crate::stores::nsite::PinnedNsite),
}

impl FastPassEntry {
    pub fn wire_id(&self) -> String {
        match self {
            Self::BuiltIn(item) => item.id().to_string(),
            Self::Nsite(pinned) => pinned.fast_pass_wire_id(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::BuiltIn(item) => item.label(),
            Self::Nsite(pinned) => pinned.title.clone(),
        }
    }
}

impl FastPassPreferencesData {
    /// Migrate legacy Fast Pass wire IDs in place (`"wallet"`, `"cashu"`,
    /// `"scruple_wallet"`, `"bch_wallet"`, `"spark_wallet"` → `"wallet_hub"`)
    /// and deduplicate preserving first occurrence, even on builds where wallet
    /// features are compiled out (e.g. Play Store).
    pub fn migrate_legacy_ids(mut self) -> Self {
        let mut out = Vec::with_capacity(self.items.len());
        let mut seen = std::collections::HashSet::new();
        for raw in self.items {
            let canonical = match raw.as_str() {
                "wallet"
                | "cashu"
                | "scruple_wallet"
                | "scruple"
                | "bch_wallet"
                | "bch"
                | "bitcoincash"
                | "spark_wallet"
                | "spark" => SidebarItem::WalletHub.id().to_string(),
                _ => raw,
            };
            if seen.insert(canonical.clone()) {
                out.push(canonical);
            }
        }
        self.items = out;
        self
    }

    /// Normalized slot cap (strictly 6 or 8).
    pub fn normalized_limit(&self) -> usize {
        if self.max_slots <= MIN_FAST_PASS_SLOTS {
            MIN_FAST_PASS_SLOTS
        } else {
            MAX_FAST_PASS_SLOTS
        }
    }

    /// Resolve visible built-in apps AND pinned NIP-5A/5D sites/napplets up to `max_slots`.
    pub fn resolved_entries(&self, is_authenticated: bool) -> Vec<FastPassEntry> {
        let limit = self.normalized_limit();
        let (faith_active, marmot_active, pinned_sites) =
            if dioxus::core::Runtime::try_current().is_some() {
                use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
                let faith = SETTINGS.resolve().faith().read().is_active();
                let marmot = *nostrblue_core::lifecycle::MARMOT_OPTED_IN.read();
                let pinned = crate::stores::nsite::NSITE_PREFS.read().pinned_sites.clone();
                (faith, marmot, pinned)
            } else {
                (false, false, Vec::new())
            };
        let mut out = Vec::with_capacity(limit);
        let mut seen_ids = std::collections::HashSet::new();
        for raw in &self.items {
            if out.len() >= limit {
                break;
            }
            if let Some(addr_key) = raw.strip_prefix("nsite:") {
                if let Some(pinned) = pinned_sites
                    .iter()
                    .find(|p| p.address_key.eq_ignore_ascii_case(addr_key))
                    && seen_ids.insert(raw.to_ascii_lowercase())
                {
                    out.push(FastPassEntry::Nsite(pinned.clone()));
                }
                continue;
            }
            if let Some(item) = SidebarItem::from_id(raw)
                && !item.is_hidden()
                && (!item.requires_auth() || is_authenticated)
                && (item != SidebarItem::Faith || faith_active)
                && (item != SidebarItem::Marmot || marmot_active)
                && seen_ids.insert(item.id().to_string())
            {
                out.push(FastPassEntry::BuiltIn(item));
            }
        }
        out
    }

    /// Construct an updated Fast Pass preference from mixed wire IDs (built-in IDs
    /// and `"nsite:..."` IDs) while preserving compile-disabled / unknown IDs.
    pub fn from_edited_entries_preserving_unavailable(
        previous: &Self,
        edited_wire_ids: &[String],
        max_slots: usize,
    ) -> Self {
        let limit = if max_slots <= MIN_FAST_PASS_SLOTS {
            MIN_FAST_PASS_SLOTS
        } else {
            MAX_FAST_PASS_SLOTS
        };
        let mut items: Vec<String> = edited_wire_ids.iter().take(limit).cloned().collect();
        for raw in &previous.items {
            if raw.starts_with("nsite:") {
                continue;
            }
            let unavailable = match SidebarItem::from_id(raw) {
                Some(item) => !item.is_feature_enabled(),
                None => true,
            };
            if unavailable && !items.iter().any(|existing| existing == raw) {
                items.push(raw.clone());
            }
        }
        Self {
            items,
            max_slots: limit,
        }
        .migrate_legacy_ids()
    }

    /// Construct an updated Fast Pass preference while preserving any IDs from
    /// `previous` that are unknown, pinned `"nsite:..."`, or disabled in this build.
    pub fn from_edited_preserving_unavailable(
        previous: &Self,
        edited: &[SidebarItem],
        max_slots: usize,
    ) -> Self {
        let limit = if max_slots <= MIN_FAST_PASS_SLOTS {
            MIN_FAST_PASS_SLOTS
        } else {
            MAX_FAST_PASS_SLOTS
        };
        let mut items: Vec<String> = edited
            .iter()
            .take(limit)
            .map(|item| item.id().to_string())
            .collect();
        for raw in &previous.items {
            let unavailable = match SidebarItem::from_id(raw) {
                Some(item) => !item.is_feature_enabled(),
                None => true,
            };
            if unavailable && !items.iter().any(|existing| existing == raw) {
                items.push(raw.clone());
            }
        }
        Self {
            items,
            max_slots: limit,
        }
        .migrate_legacy_ids()
    }
}

/// Default sidebar configuration — rebalanced so essentials (Messages, Photos,
/// Verts, Articles, Music) live on the pinned primary rail.
pub fn default_sidebar_items() -> Vec<SidebarItem> {
    vec![
        SidebarItem::Home,
        SidebarItem::Explore,
        SidebarItem::Notifications,
        SidebarItem::Messages,
        SidebarItem::Photos,
        SidebarItem::Verts,
        SidebarItem::Articles,
        SidebarItem::Music,
        #[cfg(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "btc",
            feature = "spark"
        ))]
        SidebarItem::WalletHub,
        SidebarItem::Videos,
        SidebarItem::Live,
        SidebarItem::Nests,
        SidebarItem::Podcasts,
        SidebarItem::Radio,
        SidebarItem::VoiceMessages,
        SidebarItem::Polls,
        SidebarItem::Recipes,
        SidebarItem::Events,
        SidebarItem::Calendar,
        SidebarItem::Wiki,
        SidebarItem::PinBoards,
        SidebarItem::Communities,
        SidebarItem::Groups,
        SidebarItem::Marmot,
        SidebarItem::Topics,
        SidebarItem::Chats,
        SidebarItem::AIChat,
        SidebarItem::Shop,
        SidebarItem::Mostro,
        SidebarItem::Code,
        SidebarItem::Workouts,
        SidebarItem::Games,
        SidebarItem::Sites,
        SidebarItem::Faith,
        SidebarItem::Publications,
        SidebarItem::Citations,
        SidebarItem::Nips,
        SidebarItem::Bookmarks,
        SidebarItem::WebBookmarks,
        SidebarItem::Highlights,
        SidebarItem::Trending,
        SidebarItem::Lists,
        SidebarItem::Packs,
        SidebarItem::Badges,
        SidebarItem::Attestations,
        SidebarItem::Blossom,
        SidebarItem::Places,
        SidebarItem::Maps,
        SidebarItem::Weather,
        SidebarItem::Profile,
        SidebarItem::Settings,
    ]
}
/// Global state for sidebar items
pub static SIDEBAR_ITEMS: GlobalSignal<Vec<SidebarItem>> = Signal::global(default_sidebar_items);
pub static SIDEBAR_SLOT_COUNT: GlobalSignal<usize> = Signal::global(|| DEFAULT_MAIN_SIDEBAR_SLOTS);
/// Global state for the user's customizable Fast Pass quick-access shelf
pub static FAST_PASS_PREFS: GlobalSignal<FastPassPreferencesData> =
    Signal::global(FastPassPreferencesData::default);
/// NIP-78 load state for sidebar preferences
pub static SIDEBAR_STATE: GlobalSignal<Nip78LoadState> = Signal::global(Nip78LoadState::default);
pub fn compute_visible_items(
    items: &[SidebarItem],
    is_authenticated: bool,
) -> Vec<SidebarItem> {
    let (faith_active, marmot_active) = if dioxus::core::Runtime::try_current().is_some() {
        use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
        (
            SETTINGS.resolve().faith().read().is_active(),
            *nostrblue_core::lifecycle::MARMOT_OPTED_IN.read(),
        )
    } else {
        (false, false)
    };
    items
        .iter()
        .filter(|item| {
            !item.is_hidden()
                && (!item.requires_auth() || is_authenticated)
                && (**item != SidebarItem::Faith || faith_active)
                && (**item != SidebarItem::Marmot || marmot_active)
        })
        .cloned()
        .collect()
}

pub fn compute_page_items(
    visible: &[SidebarItem],
    slot_count: usize,
    page: usize,
) -> Vec<SidebarItem> {
    visible
        .iter()
        .skip(page * slot_count)
        .take(slot_count)
        .cloned()
        .collect()
}


/// Load cached sidebar preferences from localStorage
fn load_cached_sidebar() -> Option<SidebarPreferencesData> {
    storage::get::<String>(SIDEBAR_LOCAL_STORAGE_KEY)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
}
/// Cache sidebar preferences to legacy localStorage key (called on apply & save).
pub(crate) fn cache_sidebar(data: &SidebarPreferencesData) {
    if let Ok(json) = serde_json::to_string(data) {
        let _ = storage::set(SIDEBAR_LOCAL_STORAGE_KEY, &json);
    }
}
/// Initialize sidebar from localStorage cache (synchronous, for instant UI)
/// Call this during app init BEFORE async client initialization
pub fn init_sidebar_from_cache() {
    if let Some(raw_cached) = load_cached_sidebar() {
        let needs_rewrite = raw_cached.version < crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION;
        let cached = raw_cached.migrate_to_latest();
        if !cached.items_order.is_empty() {
            log::info!(
                "Initialized {} sidebar items from localStorage",
                cached.items_order.len()
            );
            if needs_rewrite {
                cache_sidebar(&cached);
            }
            *SIDEBAR_ITEMS.write() = cached.items_order;
            *SIDEBAR_SLOT_COUNT.write() = cached.items_per_page;
        }
    }
}
/// Load sidebar preferences from Nostr relays (NIP-78)
/// Uses a 3-step loading strategy for reliability:
/// 1. Load from localStorage first for instant UI
/// 2. Query local database (nostr-sdk caches events)
/// 3. Fetch from relays to sync any updates
///
/// A migration fallback: `user_prefs::migration` calls it only when the
/// unified `nostr.blue/prefs` blob was not applied, so it never runs
/// alongside the blob it would otherwise race.
pub async fn load_sidebar_preferences() {
    {
        let state = SIDEBAR_STATE.read().clone();
        if state.is_loading() {
            return;
        }
        *SIDEBAR_STATE.write() = Nip78LoadState::Loading;
    }
    let generation = auth_store::session_generation();
    log::info!("Loading sidebar preferences...");
    let mut loaded_from_cache = false;
    if let Some(cached) = load_cached_sidebar() {
        let cached = cached.migrate_to_latest();
        log::info!(
            "Loaded {} sidebar items from localStorage",
            cached.items_order.len()
        );
        *SIDEBAR_ITEMS.write() = cached.items_order;
        *SIDEBAR_SLOT_COUNT.write() = cached.items_per_page;
        loaded_from_cache = true;
    }
    if !auth_store::is_authenticated() {
        log::info!(
            "Not authenticated, using {} sidebar",
            if loaded_from_cache {
                "cached"
            } else {
                "default"
            }
        );
        *SIDEBAR_STATE.write() = Nip78LoadState::LoadedDefaults;
        return;
    }
    let client = match nostr_client::NOSTR_CLIENT.read().as_ref() {
        Some(c) => c.clone(),
        None => {
            log::warn!("Client not initialized");
            *SIDEBAR_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else {
                Nip78LoadState::Failed("Client not initialized".into())
            };
            return;
        }
    };
    let pubkey_str = auth_store::AUTH_STATE.read().pubkey.clone();
    let pubkey = match pubkey_str.as_ref() {
        Some(pk_str) => {
            match nostr::key::PublicKey::from_bech32(pk_str)
                .or_else(|_| nostr::key::PublicKey::from_hex(pk_str))
            {
                Ok(pk) => pk,
                    Err(e) => {
                    log::error!("Invalid pubkey: {}", e);
                    *SIDEBAR_STATE.write() = if loaded_from_cache {
                        Nip78LoadState::Loaded
                    } else {
                        Nip78LoadState::Failed(format!("Invalid pubkey: {}", e))
                    };
                    return;
                }
            }
        }
        None => {
            log::warn!("No pubkey available");
            *SIDEBAR_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else {
                Nip78LoadState::Failed("No pubkey available".into())
            };
            return;
        }
    };
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(APP_DATA_KIND))
        .identifier(SIDEBAR_D_TAG)
        .limit(1);
    if let Ok(db_events) = client.database().query(filter.clone()).await
        && let Some(event) = db_events.into_iter().max_by_key(|event| event.created_at) {
            log::info!("Found sidebar preference in local database: {}", event.id);
            if let Ok(data) = serde_json::from_str::<SidebarPreferencesData>(&event.content) {
                let data = data.migrate_to_latest();
                if !data.items_order.is_empty() {
                    *SIDEBAR_ITEMS.write() = data.items_order.clone();
                    *SIDEBAR_SLOT_COUNT.write() = data.items_per_page;
                    cache_sidebar(&data);
                    loaded_from_cache = true;
                }
            }
        }
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "sidebar_store::load_sidebar_preferences",
    )
    .await;
    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session must not apply the previous
    // account's data under the next one.
    if !auth_store::session_current(generation) {
        log::info!("Sidebar load: session changed during fetch, not applying");
        return;
    }
    match fetched {
        Ok(Some(event)) => {
            log::info!("Found sidebar preference event from relays: {}", event.id);
            match serde_json::from_str::<SidebarPreferencesData>(&event.content) {
                Ok(data) => {
                    let data = data.migrate_to_latest();
                    if !data.items_order.is_empty() {
                        log::info!(
                            "Loaded {} sidebar items from Nostr relays",
                            data.items_order.len()
                        );
                        *SIDEBAR_ITEMS.write() = data.items_order.clone();
                        *SIDEBAR_SLOT_COUNT.write() = data.items_per_page;
                        cache_sidebar(&data);
                    }
                    *SIDEBAR_STATE.write() = Nip78LoadState::Loaded;
                }
                Err(e) => {
                    log::warn!("Failed to parse sidebar data: {}", e);
                    *SIDEBAR_STATE.write() = if loaded_from_cache {
                        Nip78LoadState::Loaded
                    } else {
                        Nip78LoadState::Failed(format!("Parse error: {}", e))
                    };
                }
            }
        }
        Ok(None) => {
            log::info!("No sidebar preferences found on relays");
            *SIDEBAR_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else if !*USER_RELAYS_APPLIED.peek() {
                Nip78LoadState::Failed(
                    "User relays not applied, retry needed".into(),
                )
            } else {
                Nip78LoadState::LoadedDefaults
            };
        }
        Err(e) => {
            log::warn!("Failed to fetch sidebar preferences: {}", e);
            *SIDEBAR_STATE.write() = if loaded_from_cache {
                Nip78LoadState::Loaded
            } else {
                Nip78LoadState::Failed(e.to_string())
            };
        }
    }
}
/// Save sidebar preferences optimistically to local cache and enqueue
/// encrypted NIP-78 sync when authenticated (never blocks on relay readiness).
pub async fn save_sidebar_preferences(
    items: Vec<SidebarItem>,
    items_per_page: usize,
) -> Result<(), String> {
    let items_per_page = items_per_page.clamp(1, MAX_MAIN_SIDEBAR_SLOTS);
    let mut items = items;
    for variant in SidebarItem::iter() {
        if !variant.is_hidden() && !items.contains(&variant) {
            items.push(variant);
        }
    }
    log::info!(
        "Saving {} sidebar items with {} pinned slots...",
        items.len(),
        items_per_page
    );
    let data = SidebarPreferencesData {
        items_order: items.clone(),
        items_per_page,
        version: crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION,
    };
    cache_sidebar(&data);
    *SIDEBAR_ITEMS.write() = items;
    *SIDEBAR_SLOT_COUNT.write() = items_per_page;
    crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
    // Publish strictly via the encrypted unified NIP-78 preferences blob
    // (no plaintext kind-30078 dual-publish).
    if auth_store::is_authenticated() {
        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    }
    Ok(())
}

/// Save Fast Pass quick-access preferences optimistically and sync via NIP-78.
pub async fn save_fast_pass_preferences(prefs: FastPassPreferencesData) {
    *FAST_PASS_PREFS.write() = prefs.migrate_legacy_ids();
    crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
    if auth_store::is_authenticated() {
        crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    }
}

/// 1-tap pin a NIP-5A site or NIP-5D napplet into BOTH `NSITE_PREFS.pinned_sites`
/// (shown in Desktop Sidebar / Tablet Compact Rail / `/sites` Pinned) AND the
/// user's `Fast Pass` quick-access shelf.
pub async fn pin_nsite_to_fast_pass(manifest: &nostrblue_protocol::nsite::NsiteManifest) {
    let pinned = crate::stores::nsite::pin_site(manifest).await;
    let wire_id = pinned.fast_pass_wire_id();
    let mut fp = FAST_PASS_PREFS.peek().clone();
    if !fp.items.iter().any(|x| x.eq_ignore_ascii_case(&wire_id)) {
        let limit = fp.normalized_limit();
        if fp.items.len() < limit {
            fp.items.push(wire_id);
        } else if let Some(last_builtin_idx) = fp
            .items
            .iter()
            .enumerate()
            .rev()
            .find(|(_, id)| !id.starts_with("nsite:"))
            .map(|(i, _)| i)
        {
            fp.items[last_builtin_idx] = wire_id;
        } else {
            fp.items.insert(0, wire_id);
        }
        save_fast_pass_preferences(fp).await;
    }
}

/// Unpin a NIP-5A/5D site from BOTH `NSITE_PREFS.pinned_sites` and `FAST_PASS_PREFS`.
pub async fn unpin_nsite_from_fast_pass(address_key: &str) {
    crate::stores::nsite::unpin_site(address_key).await;
    let wire_id = format!("nsite:{address_key}");
    let mut fp = FAST_PASS_PREFS.peek().clone();
    let before = fp.items.len();
    fp.items.retain(|x| !x.eq_ignore_ascii_case(&wire_id));
    if fp.items.len() != before {
        save_fast_pass_preferences(fp).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_bible_and_quran_sidebar_items_migrate_and_deduplicate_into_faith() {
        let legacy_json = r#"{
            "items_order": ["home", "bible", "explore", "quran", "settings"],
            "items_per_page": 12,
            "version": 2
        }"#;
        let parsed: SidebarPreferencesData =
            serde_json::from_str(legacy_json).expect("legacy sidebar JSON deserializes");
        let migrated = parsed.migrate_to_latest();
        let faith_count = migrated
            .items_order
            .iter()
            .filter(|i| **i == SidebarItem::Faith)
            .count();
        #[cfg(feature = "scripture")]
        {
            assert_eq!(faith_count, 1);
            // Preserves the first position (where "bible" appeared: index 1).
            assert_eq!(migrated.items_order[1], SidebarItem::Faith);
        }
        #[cfg(not(feature = "scripture"))]
        {
            assert_eq!(faith_count, 0);
        }
    }

    #[test]
    fn legacy_wallet_ids_migrate_to_wallet_hub_across_sidebar_and_fast_pass() {
        let has_wallet_hub = cfg!(any(
            feature = "cashu",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        ));

        // Case 1: Only "wallet" present -> migrates in-place to "wallet_hub" and never re-emits legacy IDs.
        let wallet_only: SidebarPreferencesData = serde_json::from_str(
            r#"{"items_order": ["home", "wallet", "explore"], "items_per_page": 8, "version": 2}"#,
        )
        .expect("wallet-only sidebar deserializes");
        let migrated = wallet_only.migrate_to_latest();
        assert_eq!(migrated.version, crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION);
        let serialized = serde_json::to_string(&migrated).expect("serialize migrated sidebar");
        assert!(!serialized.contains("\"wallet\""));
        assert!(!serialized.contains("\"cashu\""));
        if has_wallet_hub {
            assert_eq!(migrated.items_order[1], SidebarItem::WalletHub);
            assert!(serialized.contains("\"wallet_hub\""));
        } else {
            assert!(!migrated.items_order.contains(&SidebarItem::WalletHub));
        }

        // Case 2: Multiple legacy standalone wallet items present -> collapse to a single WalletHub at first occurrence.
        let multi: SidebarPreferencesData = serde_json::from_str(
            r#"{"items_order": ["home", "spark_wallet", "explore", "cashu", "bch_wallet", "scruple_wallet"], "items_per_page": 8, "version": 2}"#,
        )
        .expect("multi legacy wallet sidebar deserializes");
        let migrated_multi = multi.migrate_to_latest();
        let hub_count = migrated_multi
            .items_order
            .iter()
            .filter(|i| **i == SidebarItem::WalletHub)
            .count();
        if has_wallet_hub {
            assert_eq!(hub_count, 1);
            assert_eq!(migrated_multi.items_order[1], SidebarItem::WalletHub);
        } else {
            assert_eq!(hub_count, 0);
        }

        // Case 3: None present -> appends WalletHub only when wallet feature enabled.
        let neither: SidebarPreferencesData = serde_json::from_str(
            r#"{"items_order": ["home", "explore"], "items_per_page": 8, "version": 2}"#,
        )
        .expect("neither sidebar deserializes");
        let migrated_neither = neither.migrate_to_latest();
        let serialized_neither = serde_json::to_string(&migrated_neither).unwrap();
        assert!(!serialized_neither.contains("\"wallet\""));
        assert_eq!(
            migrated_neither.items_order.contains(&SidebarItem::WalletHub),
            has_wallet_hub
        );

        // Fast Pass: all legacy wallet wire IDs normalize to "wallet_hub" and deduplicate even on playstore.
        let fp_wallet_only = FastPassPreferencesData {
            items: vec!["photos".into(), "wallet".into(), "music".into()],
            max_slots: 8,
        }
        .migrate_legacy_ids();
        assert_eq!(fp_wallet_only.items, vec!["photos", "wallet_hub", "music"]);

        let fp_multi = FastPassPreferencesData {
            items: vec![
                "photos".into(),
                "cashu".into(),
                "music".into(),
                "spark_wallet".into(),
                "bch_wallet".into(),
                "scruple_wallet".into(),
            ],
            max_slots: 8,
        }
        .migrate_legacy_ids();
        assert_eq!(fp_multi.items, vec!["photos", "wallet_hub", "music"]);

        let fp_neither = FastPassPreferencesData {
            items: vec!["photos".into(), "music".into()],
            max_slots: 8,
        }
        .migrate_legacy_ids();
        assert_eq!(fp_neither.items, vec!["photos", "music"]);

        let fp_defaults = default_fast_pass_ids();
        assert!(fp_defaults.contains(&"wallet_hub".to_string()));
        assert!(!fp_defaults.contains(&"wallet".to_string()));
        assert!(!fp_defaults.contains(&"cashu".to_string()));
        assert_eq!(SidebarItem::from_id("wallet"), Some(SidebarItem::WalletHub));
        assert_eq!(SidebarItem::from_id("cashu"), Some(SidebarItem::WalletHub));
        assert_eq!(SidebarItem::from_id("spark_wallet"), Some(SidebarItem::WalletHub));
        assert_eq!(SidebarItem::from_id("bch_wallet"), Some(SidebarItem::WalletHub));
        assert_eq!(SidebarItem::from_id("scruple_wallet"), Some(SidebarItem::WalletHub));
        assert_eq!(SidebarItem::WalletHub.id(), "wallet_hub");
    }

    #[test]
    fn sidebar_item_all_is_exhaustive_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for item in SidebarItem::iter() {
            assert!(seen.insert(item), "duplicate SidebarItem in ALL: {item:?}");
            // Exhaustive match without wildcard guarantees adding a new variant
            // fails to compile unless it is also added to `SidebarItem::ALL`.
            match item {
                SidebarItem::Home
                | SidebarItem::Explore
                | SidebarItem::Articles
                | SidebarItem::Music
                | SidebarItem::Photos
                | SidebarItem::Videos
                | SidebarItem::Live
                | SidebarItem::Verts
                | SidebarItem::Notifications
                | SidebarItem::Messages
                | SidebarItem::Marmot
                | SidebarItem::Bookmarks
                | SidebarItem::Profile
                | SidebarItem::Settings
                | SidebarItem::VoiceMessages
                | SidebarItem::Polls
                | SidebarItem::Workouts
                | SidebarItem::WebBookmarks
                | SidebarItem::Podcasts
                | SidebarItem::Radio
                | SidebarItem::WalletHub
                | SidebarItem::Mostro
                | SidebarItem::Communities
                | SidebarItem::Topics
                | SidebarItem::Events
                | SidebarItem::Calendar
                | SidebarItem::Recipes
                | SidebarItem::PinBoards
                | SidebarItem::Trending
                | SidebarItem::Nips
                | SidebarItem::Badges
                | SidebarItem::Attestations
                | SidebarItem::Citations
                | SidebarItem::Code
                | SidebarItem::Lists
                | SidebarItem::Packs
                | SidebarItem::Chats
                | SidebarItem::Dvm
                | SidebarItem::Wiki
                | SidebarItem::Groups
                | SidebarItem::Publications
                | SidebarItem::Shop
                | SidebarItem::Blossom
                | SidebarItem::Sites
                | SidebarItem::Faith
                | SidebarItem::Highlights
                | SidebarItem::AIChat
                | SidebarItem::Nests
                | SidebarItem::Weather
                | SidebarItem::Games
                | SidebarItem::Places
                | SidebarItem::Maps => {}
            }
        }
        assert_eq!(seen.len(), SidebarItem::ALL.len());
        assert_eq!(SidebarItem::ALL.len(), 52);
    }

    #[test]
    fn trending_and_web_bookmarks_are_discoverable_and_migrated() {
        assert!(!SidebarItem::Trending.is_hidden());
        assert!(!SidebarItem::WebBookmarks.is_hidden());
        assert!(!SidebarItem::Trending.requires_auth());
        assert!(!SidebarItem::WebBookmarks.requires_auth());
        assert_eq!(
            SidebarItem::Trending.directory_group(),
            Some(AppDirectoryGroup::ToolsMoneyAndLife)
        );
        assert_eq!(
            SidebarItem::WebBookmarks.directory_group(),
            Some(AppDirectoryGroup::CommunityAndReading)
        );

        let legacy: SidebarPreferencesData = serde_json::from_str(
            r#"{"items_order": ["home", "explore", "bookmarks"], "items_per_page": 8, "version": 2}"#,
        )
        .unwrap();
        let migrated = legacy.migrate_to_latest();
        assert!(migrated.items_order.contains(&SidebarItem::Trending));
        assert!(migrated.items_order.contains(&SidebarItem::WebBookmarks));
        // Preserves pinned slots at the front without disturbing user order.
        assert_eq!(migrated.items_order[0], SidebarItem::Home);
        assert_eq!(migrated.items_order[1], SidebarItem::Explore);
    }

    #[test]
    fn citations_and_nips_are_discoverable_and_migrated() {
        assert!(!SidebarItem::Citations.is_hidden());
        assert!(!SidebarItem::Nips.is_hidden());
        assert!(!SidebarItem::Citations.requires_auth());
        assert!(!SidebarItem::Nips.requires_auth());
        assert_eq!(
            SidebarItem::Citations.directory_group(),
            Some(AppDirectoryGroup::CommunityAndReading)
        );
        assert_eq!(
            SidebarItem::Nips.directory_group(),
            Some(AppDirectoryGroup::CommunityAndReading)
        );

        let legacy: SidebarPreferencesData = serde_json::from_str(
            r#"{"items_order": ["home", "explore", "wiki"], "items_per_page": 8, "version": 2}"#,
        )
        .unwrap();
        let migrated = legacy.migrate_to_latest();
        assert!(migrated.items_order.contains(&SidebarItem::Citations));
        assert!(migrated.items_order.contains(&SidebarItem::Nips));
        assert_eq!(migrated.items_order[0], SidebarItem::Home);
        assert_eq!(migrated.items_order[1], SidebarItem::Explore);
        assert_eq!(migrated.items_order[2], SidebarItem::Wiki);
    }
}
