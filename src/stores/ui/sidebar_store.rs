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
use strum::{EnumIter, IntoEnumIterator};
/// State for NIP-78 data loading operations
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Nip78LoadState {
    /// Initial state, not yet attempted
    #[default]
    Pending,
    /// Currently loading from relays
    Loading,
    /// Successfully loaded from relays
    Loaded,
    /// Using defaults (not authenticated, no data found, or parse error)
    LoadedDefaults,
    /// Network/fetch error - candidate for retry when relay connects
    Failed(String),
}
impl Nip78LoadState {
    /// Returns true if data is ready (loaded, defaults, or pending with defaults)
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Loaded | Self::LoadedDefaults | Self::Pending)
    }
    /// Returns true if load failed and should be retried
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
    /// Returns true if currently loading (prevents duplicate loads)
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }
}
/// All customizable sidebar navigation items
/// Auth-required items will be filtered at render time when user is logged out
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, EnumIter)]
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
    Bookmarks,
    Profile,
    Settings,
    VoiceMessages,
    Polls,
    Workouts,
    WebBookmarks,
    Podcasts,
    Radio,
    Wallet,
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
impl SidebarItem {
    /// Returns true if this item requires authentication
    pub fn requires_auth(&self) -> bool {
        match self {
            SidebarItem::Photos
                | SidebarItem::Videos
                | SidebarItem::Live
                | SidebarItem::Profile
                | SidebarItem::Notifications
                | SidebarItem::Messages
                | SidebarItem::Bookmarks
                | SidebarItem::Settings
                | SidebarItem::VoiceMessages
            | SidebarItem::Polls
            | SidebarItem::Workouts
            | SidebarItem::WebBookmarks
                | SidebarItem::Lists
                | SidebarItem::Badges
                | SidebarItem::Citations
             | SidebarItem::Blossom
             | SidebarItem::AIChat
             | SidebarItem::Groups
             | SidebarItem::Nests => true,
            #[cfg(feature = "cashu")]
            SidebarItem::Wallet => true,
            _ => false,
        }
    }
    /// Whether this item's vertical is enabled at compile time via Cargo features.
    pub fn is_feature_enabled(&self) -> bool {
        match self {
            SidebarItem::Wallet => cfg!(feature = "cashu"),
            SidebarItem::Mostro => cfg!(feature = "mostro"),
            SidebarItem::Code => cfg!(feature = "code_hosting"),
            SidebarItem::Shop => cfg!(feature = "marketplace"),
            SidebarItem::Faith => cfg!(feature = "scripture"),
            SidebarItem::AIChat => cfg!(feature = "ai_chat"),
            SidebarItem::Games => cfg!(feature = "chess"),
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
        !self.is_feature_enabled()
            || matches!(
                self,
                SidebarItem::Citations
                    | SidebarItem::WebBookmarks
                    | SidebarItem::Trending
                    | SidebarItem::Nips
                    | SidebarItem::Dvm
            )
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
            SidebarItem::Bookmarks => tr("nav.bookmarks"),
            SidebarItem::Profile => tr("nav.profile"),
            SidebarItem::Settings => tr("nav.settings"),
            SidebarItem::VoiceMessages => tr("nav.voice_messages"),
            SidebarItem::Polls => tr("nav.polls"),
            SidebarItem::Workouts => tr("nav.workouts"),
            SidebarItem::WebBookmarks => tr("nav.web_bookmarks"),
            SidebarItem::Podcasts => tr("nav.podcasts"),
            SidebarItem::Radio => tr("nav.radio"),
            #[cfg(feature = "cashu")]
            SidebarItem::Wallet => tr("nav.wallet"),
            #[cfg(not(feature = "cashu"))]
            SidebarItem::Wallet => String::new(),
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
            SidebarItem::Faith => {
                if dioxus_core::Runtime::try_current().is_some() {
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
            SidebarItem::Explore => Some(Route::Explore {}),
            SidebarItem::Articles => Some(Route::Articles {}),
            SidebarItem::Music => Some(Route::MusicHome {}),
            SidebarItem::Photos => Some(Route::Photos {}),
            SidebarItem::Videos => Some(Route::Videos {}),
            SidebarItem::Live => Some(Route::VideosLive {}),
            SidebarItem::Verts => Some(Route::VideosVerts {}),
            SidebarItem::Notifications => Some(Route::Notifications {}),
            SidebarItem::Messages => Some(Route::DMs {}),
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
            #[cfg(feature = "cashu")]
            SidebarItem::Wallet => Some(Route::CashuWallet {}),
            #[cfg(not(feature = "cashu"))]
            SidebarItem::Wallet => None,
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
            SidebarItem::Shop => Some(Route::ShopHome {}),
            #[cfg(not(feature = "marketplace"))]
            SidebarItem::Shop => None,
            SidebarItem::Blossom => Some(Route::BlossomPage {}),
            #[cfg(feature = "scripture")]
            SidebarItem::Faith => Some(Route::FaithHome { tab: None }),
            #[cfg(not(feature = "scripture"))]
            SidebarItem::Faith => None,
            SidebarItem::Highlights => Some(Route::Highlights {}),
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
            #[cfg(feature = "chess")]
            SidebarItem::Games => Some(Route::GamesHub {}),
            #[cfg(not(feature = "chess"))]
            SidebarItem::Games => None,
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
            version: 2,
        }
    }
}
impl SidebarPreferencesData {
    /// Migrate v1 format to v2 by deduplicating legacy aliases and appending
    /// any missing variants.
    pub fn migrate_to_v2(mut self) -> Self {
        if self.version < 2 {
            self.version = 2;
        }
        // Deduplicate preserving first occurrence (e.g. legacy lists carrying
        // both `"bible"` and `"quran"` collapse cleanly into a single `Faith`).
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
/// Default main sidebar slot count (items beyond this go to More menu)
pub const DEFAULT_MAIN_SIDEBAR_SLOTS: usize = 12;
/// Maximum items allowed in main sidebar
pub const MAX_MAIN_SIDEBAR_SLOTS: usize = 20;
/// Default sidebar configuration — all variants in a sensible default order
pub fn default_sidebar_items() -> Vec<SidebarItem> {
    vec![
        SidebarItem::Home,
        SidebarItem::Explore,
        SidebarItem::Music,
        SidebarItem::Podcasts,
        SidebarItem::Photos,
        SidebarItem::Verts,
        SidebarItem::Events,
        SidebarItem::AIChat,
        SidebarItem::PinBoards,
        SidebarItem::Notifications,
        SidebarItem::Profile,
        SidebarItem::Settings,
        SidebarItem::Packs,
        SidebarItem::Messages,
        SidebarItem::Articles,
        SidebarItem::Shop,
        SidebarItem::Communities,
        SidebarItem::Groups,
        SidebarItem::Topics,
        SidebarItem::Radio,
        SidebarItem::Videos,
        SidebarItem::Live,
        SidebarItem::Nests,
        SidebarItem::Games,
        SidebarItem::Faith,
        SidebarItem::Mostro,
        SidebarItem::VoiceMessages,
        SidebarItem::Polls,
        SidebarItem::Workouts,
        SidebarItem::Chats,
        SidebarItem::Lists,
        SidebarItem::Recipes,
        SidebarItem::Wiki,
        SidebarItem::Bookmarks,
        #[cfg(feature = "cashu")]
        SidebarItem::Wallet,
        SidebarItem::Calendar,
        SidebarItem::Badges,
        SidebarItem::Attestations,
        SidebarItem::Code,
        SidebarItem::Publications,
        SidebarItem::Blossom,
        SidebarItem::Highlights,
        SidebarItem::Places,
        SidebarItem::Maps,
    ]
}
/// Global state for sidebar items
pub static SIDEBAR_ITEMS: GlobalSignal<Vec<SidebarItem>> = Signal::global(default_sidebar_items);
pub static SIDEBAR_SLOT_COUNT: GlobalSignal<usize> = Signal::global(|| DEFAULT_MAIN_SIDEBAR_SLOTS);
/// NIP-78 load state for sidebar preferences
pub static SIDEBAR_STATE: GlobalSignal<Nip78LoadState> = Signal::global(Nip78LoadState::default);
pub fn compute_visible_items(
    items: &[SidebarItem],
    is_authenticated: bool,
) -> Vec<SidebarItem> {
    let faith_active = if dioxus_core::Runtime::try_current().is_some() {
        use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
        SETTINGS.resolve().faith().read().is_active()
    } else {
        false
    };
    items
        .iter()
        .filter(|item| {
            !item.is_hidden()
                && (!item.requires_auth() || is_authenticated)
                && (**item != SidebarItem::Faith || faith_active)
        })
        .cloned()
        .collect()
}

pub fn compute_total_pages(visible_count: usize, slot_count: usize) -> usize {
    if slot_count == 0 {
        return 1;
    }
    visible_count.div_ceil(slot_count).max(1)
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
/// Save sidebar preferences to localStorage
fn cache_sidebar(data: &SidebarPreferencesData) {
    if let Ok(json) = serde_json::to_string(data) {
        let _ = storage::set(SIDEBAR_LOCAL_STORAGE_KEY, &json);
    }
}
/// Initialize sidebar from localStorage cache (synchronous, for instant UI)
/// Call this during app init BEFORE async client initialization
pub fn init_sidebar_from_cache() {
    if let Some(cached) = load_cached_sidebar() {
        let cached = cached.migrate_to_v2();
        if !cached.items_order.is_empty() {
            log::info!(
                "Initialized {} sidebar items from localStorage",
                cached.items_order.len()
            );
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
        let cached = cached.migrate_to_v2();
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
                let data = data.migrate_to_v2();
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
                    let data = data.migrate_to_v2();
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
/// Save sidebar preferences to Nostr relays (NIP-78)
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
        "Saving {} sidebar items with {} per page to Nostr (NIP-78)...",
        items.len(),
        items_per_page
    );
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    nostr_client::ensure_relays_ready(&client).await;
    let data = SidebarPreferencesData {
        items_order: items.clone(),
        items_per_page,
        version: 2,
    };
    cache_sidebar(&data);
    *SIDEBAR_ITEMS.write() = items;
    *SIDEBAR_SLOT_COUNT.write() = items_per_page;
    // Publish strictly via the encrypted unified NIP-78 preferences blob
    // (no plaintext kind-30078 dual-publish).
    crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
    Ok(())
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
        let migrated = parsed.migrate_to_v2();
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
}
