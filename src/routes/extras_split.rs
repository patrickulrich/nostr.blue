//! Secondary root-crate verticals, viewers, legal pages, onboarding welcome,
//! and settings sub-pages wrapped behind a single coarse `wasm-split` boundary
//! (`module = "extras"`).
//!
//! Keeps recipes, pinboards, games/chess (`rschess` + `nostrblue-chess`),
//! nests (`nests_audio`), sites, workouts, badges, attestations, packs,
//! zapgoals, voice messages, polls, highlights, web bookmarks, blossom, DVM,
//! relay explorer, welcome, publish queue, legal/about, and non-wallet
//! settings pages out of the first-visit `main.wasm` payload.

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static EXTRAS_CHUNK_INIT: Once = Once::new();

fn ensure_extras_chunk_initialized() {
    EXTRAS_CHUNK_INIT.call_once(|| {
        #[cfg(feature = "chess")]
        lifecycle::register_chess_relays_provider(
            crate::stores::chess::chess_config::chess_relay_urls,
        );
        #[cfg(feature = "nests")]
        lifecycle::register_room_relays_provider(|| {
            match crate::stores::social::nest_room_store::NEST_ROOM.try_peek() {
                Ok(state) => state.pool_added_relays.iter().cloned().collect(),
                Err(e) => {
                    log::warn!(
                        "Active-room relay registry unreadable ({}); sweep sees no room relays",
                        e
                    );
                    std::collections::HashSet::new()
                }
            }
        });
        lifecycle::register_vertical_signal_reset_hook(|| {
            crate::stores::webbookmarks::reset();
            crate::stores::dvm_store::reset_account_state();
            crate::stores::fitness_store::reset_account_state();
            crate::stores::recipe_store::clear_cache();
            crate::stores::kitchen_store::clear_kitchen_state();
            crate::stores::social::pin_boards_store::clear_cache();
            #[cfg(feature = "nests")]
            crate::stores::nest_room_store::reset();
        });
    });
}

#[cfg(test)]
pub fn ensure_extras_chunk_initialized_for_test() {
    ensure_extras_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum ExtrasChunkArgs {
    // Settings sub-pages
    Settings,
    SettingsAccount,
    SettingsAppearance,
    SettingsApps,
    SettingsBlocklist,
    SettingsMuted,
    SettingsNotifications,
    SettingsPrivacy,
    SettingsRelays,
    SettingsSafety,
    SettingsSystem,
    SettingsTrust,
    // Games & Chess
    GamesHub,
    GameDetail { naddr: String },
    GameSubmit,
    #[cfg(feature = "chess")]
    ChessHome,
    #[cfg(feature = "chess")]
    ChessGameNew,
    #[cfg(feature = "chess")]
    ChessGameDetail { game_id: String },
    #[cfg(feature = "chess")]
    ChessPgnViewer { note_id: String },
    // Recipes
    RecipesHome,
    RecipesAll,
    RecipeKitchen,
    RecipeCookMode { naddr: String },
    RecipeNew,
    RecipeFork { naddr: String },
    RecipesByTag { tag: String },
    RecipeChef { npub: String },
    RecipeViewer { naddr: String },
    // Nests
    #[cfg(feature = "nests")]
    NestsHome,
    #[cfg(feature = "nests")]
    NestCreate { naddr: Option<String> },
    #[cfg(feature = "nests")]
    NestServers,
    #[cfg(feature = "nests")]
    NestViewer { naddr: String },
    #[cfg(feature = "nests")]
    NestMiniBar,
    #[cfg(feature = "nests")]
    NestSessionHost,
    // Pinboards
    PinBoardsHome,
    PinBoardNew,
    PinNew,
    UserPins,
    PinBoardEdit { naddr: String },
    PinboardViewer { naddr: String },
    // Sites
    SitesHome,
    SiteNew,
    SiteBrowser { address: String },
    // Workouts
    Workouts,
    WorkoutNew,
    WorkoutDetail { note_id: String },
    WorkoutViewer { note_id: String },
    ExerciseTemplateViewer { naddr: String },
    // Badges, Attestations, Packs, EmojiPack, ZapGoals
    BadgesHome,
    BadgeNew { edit: Option<String> },
    BadgeViewer { naddr: String },
    Attestations { author: Option<String> },
    AttestationViewer { naddr: String },
    PacksHome,
    PackNew,
    PackViewer { naddr: String },
    EmojiPackViewer { naddr: String },
    ZapGoalsHome,
    ZapGoalsNew,
    // Voice, Polls, Highlights, WebBookmarks
    VoiceMessages,
    VoiceMessageNew,
    VoiceViewer { voice_id: String },
    Polls,
    PollNew,
    PollViewer { noteid: String },
    Highlights {
        source: Option<String>,
        tag: Option<String>,
    },
    HighlightNew {
        url: Option<String>,
        quote: Option<String>,
        source_addr: Option<String>,
        source_event: Option<String>,
    },
    HighlightViewer {
        note_id: String,
        prefetched_event: Option<Box<NostrEvent>>,
    },
    WebBookmarks,
    WebBookmarkViewer { naddr: String },
    // Blossom, ShareIntake, DVM, Relays, Welcome, PublishQueue, Legal/About
    BlossomPage,
    ShareIntake {
        id: Option<String>,
        title: Option<String>,
        text: Option<String>,
        url: Option<String>,
    },
    Dvm,
    RelayExplorer,
    RelayDetail { relay_id: String },
    PublishQueue,
    Terms,
    Privacy,
    Cookies,
    Csae,
    About,
    AboutDonate,
}

fn render_extras_chunk(args: ExtrasChunkArgs) -> Element {
    ensure_extras_chunk_initialized();
    match args {
        // Settings
        ExtrasChunkArgs::Settings => rsx! { crate::routes::settings::Settings {} },
        ExtrasChunkArgs::SettingsAccount => rsx! { crate::routes::settings::SettingsAccount {} },
        ExtrasChunkArgs::SettingsAppearance => {
            rsx! { crate::routes::settings::SettingsAppearance {} }
        }
        ExtrasChunkArgs::SettingsApps => rsx! { crate::routes::settings::SettingsApps {} },
        ExtrasChunkArgs::SettingsBlocklist => {
            rsx! { crate::routes::settings::SettingsBlocklist {} }
        }
        ExtrasChunkArgs::SettingsMuted => rsx! { crate::routes::settings::SettingsMuted {} },
        ExtrasChunkArgs::SettingsNotifications => {
            rsx! { crate::routes::settings::SettingsNotifications {} }
        }
        ExtrasChunkArgs::SettingsPrivacy => rsx! { crate::routes::settings::SettingsPrivacy {} },
        ExtrasChunkArgs::SettingsRelays => rsx! { crate::routes::settings::SettingsRelays {} },
        ExtrasChunkArgs::SettingsSafety => rsx! { crate::routes::settings::SettingsSafety {} },
        ExtrasChunkArgs::SettingsSystem => rsx! { crate::routes::settings::SettingsSystem {} },
        ExtrasChunkArgs::SettingsTrust => rsx! { crate::routes::settings::SettingsTrust {} },
        // Games & Chess
        ExtrasChunkArgs::GamesHub => rsx! { crate::routes::games::GamesHub {} },
        ExtrasChunkArgs::GameDetail { naddr } => {
            rsx! { crate::routes::games::GameDetail { naddr } }
        }
        ExtrasChunkArgs::GameSubmit => rsx! { crate::routes::games::GameSubmit {} },
        #[cfg(feature = "chess")]
        ExtrasChunkArgs::ChessHome => rsx! { crate::routes::games::ChessHome {} },
        #[cfg(feature = "chess")]
        ExtrasChunkArgs::ChessGameNew => rsx! { crate::routes::games::ChessGameNew {} },
        #[cfg(feature = "chess")]
        ExtrasChunkArgs::ChessGameDetail { game_id } => {
            rsx! { crate::routes::games::ChessGameDetail { game_id } }
        }
        #[cfg(feature = "chess")]
        ExtrasChunkArgs::ChessPgnViewer { note_id } => {
            rsx! { crate::components::viewers::ChessPgnViewer { note_id } }
        }
        // Recipes
        ExtrasChunkArgs::RecipesHome => rsx! { crate::routes::recipes::RecipesHome {} },
        ExtrasChunkArgs::RecipesAll => rsx! { crate::routes::recipes::RecipesAll {} },
        ExtrasChunkArgs::RecipeKitchen => rsx! { crate::routes::recipes::RecipeKitchen {} },
        ExtrasChunkArgs::RecipeCookMode { naddr } => {
            rsx! { crate::routes::recipes::RecipeCookMode { naddr } }
        }
        ExtrasChunkArgs::RecipeNew => rsx! { crate::routes::recipes::RecipeNew {} },
        ExtrasChunkArgs::RecipeFork { naddr } => {
            rsx! { crate::routes::recipes::RecipeFork { naddr } }
        }
        ExtrasChunkArgs::RecipesByTag { tag } => {
            rsx! { crate::routes::recipes::RecipesByTag { tag } }
        }
        ExtrasChunkArgs::RecipeChef { npub } => {
            rsx! { crate::routes::recipes::RecipeChef { npub } }
        }
        ExtrasChunkArgs::RecipeViewer { naddr } => {
            rsx! { crate::components::viewers::RecipeViewer { naddr } }
        }
        // Nests
        #[cfg(feature = "nests")]
        ExtrasChunkArgs::NestsHome => rsx! { crate::routes::nests::NestsHome {} },
        #[cfg(feature = "nests")]
        ExtrasChunkArgs::NestCreate { naddr } => {
            rsx! { crate::routes::nests::NestCreate { naddr } }
        }
        #[cfg(feature = "nests")]
        ExtrasChunkArgs::NestServers => rsx! { crate::routes::nests::NestServers {} },
        #[cfg(feature = "nests")]
        ExtrasChunkArgs::NestViewer { naddr } => {
            rsx! { crate::components::viewers::NestViewer { naddr } }
        }
        #[cfg(feature = "nests")]
        ExtrasChunkArgs::NestMiniBar => rsx! { crate::components::nests::NestMiniBar {} },
        #[cfg(feature = "nests")]
        ExtrasChunkArgs::NestSessionHost => rsx! { crate::components::nests::NestSessionHost {} },
        // Pinboards
        ExtrasChunkArgs::PinBoardsHome => rsx! { crate::routes::pin::PinBoardsHome {} },
        ExtrasChunkArgs::PinBoardNew => rsx! { crate::routes::pin::PinBoardNew {} },
        ExtrasChunkArgs::PinNew => rsx! { crate::routes::pin::PinNew {} },
        ExtrasChunkArgs::UserPins => rsx! { crate::routes::pin::UserPins {} },
        ExtrasChunkArgs::PinBoardEdit { naddr } => {
            rsx! { crate::routes::pin::PinBoardEdit { naddr } }
        }
        ExtrasChunkArgs::PinboardViewer { naddr } => {
            rsx! { crate::components::viewers::PinboardViewer { naddr } }
        }
        // Sites
        ExtrasChunkArgs::SitesHome => rsx! { crate::routes::sites::SitesHome {} },
        ExtrasChunkArgs::SiteNew => rsx! { crate::routes::sites::SiteNew {} },
        ExtrasChunkArgs::SiteBrowser { address } => {
            rsx! { crate::routes::sites::SiteBrowser { address } }
        }
        // Workouts
        ExtrasChunkArgs::Workouts => rsx! { crate::routes::workouts::WorkoutsHome {} },
        ExtrasChunkArgs::WorkoutNew => rsx! { crate::routes::workouts::WorkoutNew {} },
        ExtrasChunkArgs::WorkoutDetail { note_id } => {
            rsx! { crate::routes::workouts::WorkoutDetail { note_id } }
        }
        ExtrasChunkArgs::WorkoutViewer { note_id } => {
            rsx! { crate::components::viewers::WorkoutViewer { note_id } }
        }
        ExtrasChunkArgs::ExerciseTemplateViewer { naddr } => {
            rsx! { crate::components::viewers::ExerciseTemplateViewer { naddr } }
        }
        // Badges, Attestations, Packs, EmojiPack, ZapGoals
        ExtrasChunkArgs::BadgesHome => rsx! { crate::routes::badges::BadgesHome {} },
        ExtrasChunkArgs::BadgeNew { edit } => rsx! { crate::routes::badges::BadgeNew { edit } },
        ExtrasChunkArgs::BadgeViewer { naddr } => {
            rsx! { crate::components::viewers::BadgeViewer { naddr } }
        }
        ExtrasChunkArgs::Attestations { author } => {
            rsx! { crate::routes::attestations::Attestations { author } }
        }
        ExtrasChunkArgs::AttestationViewer { naddr } => {
            rsx! { crate::components::viewers::AttestationViewer { naddr } }
        }
        ExtrasChunkArgs::PacksHome => rsx! { crate::routes::packs::PacksHome {} },
        ExtrasChunkArgs::PackNew => rsx! { crate::routes::packs::PackNew {} },
        ExtrasChunkArgs::PackViewer { naddr } => {
            rsx! { crate::components::viewers::PackViewer { naddr } }
        }
        ExtrasChunkArgs::EmojiPackViewer { naddr } => {
            rsx! { crate::components::viewers::EmojiPackViewer { naddr } }
        }
        ExtrasChunkArgs::ZapGoalsHome => rsx! { crate::routes::zapgoals::ZapGoalsHome {} },
        ExtrasChunkArgs::ZapGoalsNew => rsx! { crate::routes::zapgoals::ZapGoalsNew {} },
        // Voice, Polls, Highlights, WebBookmarks
        ExtrasChunkArgs::VoiceMessages => rsx! { crate::routes::voice::VoiceMessages {} },
        ExtrasChunkArgs::VoiceMessageNew => rsx! { crate::routes::voice::VoiceMessageNew {} },
        ExtrasChunkArgs::VoiceViewer { voice_id } => {
            rsx! { crate::components::viewers::VoiceViewer { voice_id } }
        }
        ExtrasChunkArgs::Polls => rsx! { crate::routes::polls::Polls {} },
        ExtrasChunkArgs::PollNew => rsx! { crate::routes::polls::PollNew {} },
        ExtrasChunkArgs::PollViewer { noteid } => {
            rsx! { crate::components::viewers::PollViewer { noteid } }
        }
        ExtrasChunkArgs::Highlights { source, tag } => {
            rsx! { crate::routes::highlights::Highlights { source, tag } }
        }
        ExtrasChunkArgs::HighlightNew {
            url,
            quote,
            source_addr,
            source_event,
        } => {
            rsx! {
                crate::routes::highlight_new::HighlightNew {
                    url,
                    quote,
                    source_addr,
                    source_event,
                }
            }
        }
        ExtrasChunkArgs::HighlightViewer {
            note_id,
            prefetched_event,
        } => {
            rsx! {
                crate::components::viewers::HighlightViewer {
                    note_id,
                    prefetched_event: prefetched_event.map(|e| *e),
                }
            }
        }
        ExtrasChunkArgs::WebBookmarks => rsx! { crate::routes::webbookmarks::WebBookmarks {} },
        ExtrasChunkArgs::WebBookmarkViewer { naddr } => {
            rsx! { crate::components::viewers::WebBookmarkViewer { naddr: Some(naddr) } }
        }
        // Blossom, ShareIntake, DVM, Relays, Welcome, PublishQueue, Legal/About
        ExtrasChunkArgs::BlossomPage => rsx! { crate::routes::blossom::BlossomPage {} },
        ExtrasChunkArgs::ShareIntake {
            id,
            title,
            text,
            url,
        } => {
            rsx! {
                crate::routes::share_intake::ShareIntake {
                    id,
                    title,
                    text,
                    url,
                }
            }
        }
        ExtrasChunkArgs::Dvm => rsx! { crate::routes::dvm::DVM {} },
        ExtrasChunkArgs::RelayExplorer => rsx! { crate::routes::relay_explorer::RelayExplorer {} },
        ExtrasChunkArgs::RelayDetail { relay_id } => {
            rsx! { crate::routes::relay_detail::RelayDetail { relay_id } }
        }
        ExtrasChunkArgs::PublishQueue => rsx! { crate::routes::publish_queue::PublishQueue {} },
        ExtrasChunkArgs::Terms => rsx! { crate::routes::terms::Terms {} },
        ExtrasChunkArgs::Privacy => rsx! { crate::routes::privacy::Privacy {} },
        ExtrasChunkArgs::Cookies => rsx! { crate::routes::cookies::Cookies {} },
        ExtrasChunkArgs::Csae => rsx! { crate::routes::csae::Csae {} },
        ExtrasChunkArgs::About => rsx! { crate::routes::about::About {} },
        ExtrasChunkArgs::AboutDonate => rsx! { crate::routes::about_donate::AboutDonate {} },
    }
}

crate::define_vertical_loader!(
    pub static EXTRAS_LOADER: ExtrasChunkArgs,
    module = "extras",
    entry = render_extras_chunk
);

// --- Settings ---
#[component]
pub fn Settings() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Settings, label: "Settings".to_string() } }
}
#[component]
pub fn SettingsAccount() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsAccount, label: "Account Settings".to_string() } }
}
#[component]
pub fn SettingsAppearance() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsAppearance, label: "Appearance".to_string() } }
}
#[component]
pub fn SettingsApps() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsApps, label: "Apps Settings".to_string() } }
}
#[component]
pub fn SettingsBlocklist() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsBlocklist, label: "Blocklist".to_string() } }
}
#[component]
pub fn SettingsMuted() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsMuted, label: "Muted".to_string() } }
}
#[component]
pub fn SettingsNotifications() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsNotifications, label: "Notification Settings".to_string() } }
}
#[component]
pub fn SettingsPrivacy() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsPrivacy, label: "Privacy Settings".to_string() } }
}
#[component]
pub fn SettingsRelays() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsRelays, label: "Relay Settings".to_string() } }
}
#[component]
pub fn SettingsSafety() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsSafety, label: "Safety Settings".to_string() } }
}
#[component]
pub fn SettingsSystem() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsSystem, label: "System Settings".to_string() } }
}
#[component]
pub fn SettingsTrust() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SettingsTrust, label: "Trust Settings".to_string() } }
}

// --- Games & Chess ---
#[component]
pub fn GamesHub() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::GamesHub, label: "Games".to_string() } }
}
#[component]
pub fn GameDetail(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::GameDetail { naddr }, label: "Game".to_string() } }
}
#[component]
pub fn GameSubmit() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::GameSubmit, label: "Submit Game".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ChessHome, label: "Chess".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessGameNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ChessGameNew, label: "New Chess Game".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessGameDetail(game_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ChessGameDetail { game_id }, label: "Chess Game".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessPgnViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ChessPgnViewer { note_id }, label: "Chess Game".to_string() } }
}

// --- Recipes ---
#[component]
pub fn RecipesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipesHome, label: "Recipes".to_string() } }
}
#[component]
pub fn RecipesAll() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipesAll, label: "All Recipes".to_string() } }
}
#[component]
pub fn RecipeKitchen() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipeKitchen, label: "Kitchen".to_string() } }
}
#[component]
pub fn RecipeCookMode(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipeCookMode { naddr }, label: "Cook Mode".to_string() } }
}
#[component]
pub fn RecipeNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipeNew, label: "New Recipe".to_string() } }
}
#[component]
pub fn RecipeFork(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipeFork { naddr }, label: "Fork Recipe".to_string() } }
}
#[component]
pub fn RecipesByTag(tag: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipesByTag { tag }, label: "Recipes".to_string() } }
}
#[component]
pub fn RecipeChef(npub: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipeChef { npub }, label: "Chef".to_string() } }
}
#[component]
pub fn RecipeViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RecipeViewer { naddr }, label: "Recipe".to_string() } }
}

// --- Nests ---
#[cfg(feature = "nests")]
#[component]
pub fn NestsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::NestsHome, label: "Nests".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestCreate(naddr: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::NestCreate { naddr }, label: "Create Nest".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestServers() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::NestServers, label: "Nest Servers".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::NestViewer { naddr }, label: "Nest".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestMiniBarLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::NestMiniBar, label: "Nest".to_string(), compact: true } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestSessionHostLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::NestSessionHost, label: "Nest".to_string(), compact: true } }
}

// --- Pinboards ---
#[component]
pub fn PinBoardsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PinBoardsHome, label: "Pinboards".to_string() } }
}
#[component]
pub fn PinBoardNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PinBoardNew, label: "New Pinboard".to_string() } }
}
#[component]
pub fn PinNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PinNew, label: "New Pin".to_string() } }
}
#[component]
pub fn UserPins() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::UserPins, label: "Pins".to_string() } }
}
#[component]
pub fn PinBoardEdit(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PinBoardEdit { naddr }, label: "Edit Pinboard".to_string() } }
}
#[component]
pub fn PinboardViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PinboardViewer { naddr }, label: "Pinboard".to_string() } }
}

// --- Sites ---
#[component]
pub fn SitesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SitesHome, label: "Sites".to_string() } }
}
#[component]
pub fn SiteNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SiteNew, label: "Publish Site".to_string() } }
}
#[component]
pub fn SiteBrowser(address: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::SiteBrowser { address }, label: "Site".to_string() } }
}

// --- Workouts ---
#[component]
pub fn Workouts() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Workouts, label: "Workouts".to_string() } }
}
#[component]
pub fn WorkoutNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::WorkoutNew, label: "New Workout".to_string() } }
}
#[component]
pub fn WorkoutDetail(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::WorkoutDetail { note_id }, label: "Workout".to_string() } }
}
#[component]
pub fn WorkoutViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::WorkoutViewer { note_id }, label: "Workout".to_string() } }
}
#[component]
pub fn ExerciseTemplateViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ExerciseTemplateViewer { naddr }, label: "Exercise".to_string() } }
}

// --- Badges, Attestations, Packs, EmojiPack, ZapGoals ---
#[component]
pub fn BadgesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::BadgesHome, label: "Badges".to_string() } }
}
#[component]
pub fn BadgeNew(edit: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::BadgeNew { edit }, label: "New Badge".to_string() } }
}
#[component]
pub fn BadgeViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::BadgeViewer { naddr }, label: "Badge".to_string() } }
}
#[component]
pub fn Attestations(author: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Attestations { author }, label: "Attestations".to_string() } }
}
#[component]
pub fn AttestationViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::AttestationViewer { naddr }, label: "Attestation".to_string() } }
}
#[component]
pub fn PacksHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PacksHome, label: "Packs".to_string() } }
}
#[component]
pub fn PackNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PackNew, label: "New Pack".to_string() } }
}
#[component]
pub fn PackViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PackViewer { naddr }, label: "Pack".to_string() } }
}
#[component]
pub fn EmojiPackViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::EmojiPackViewer { naddr }, label: "Emoji Pack".to_string() } }
}
#[component]
pub fn ZapGoalsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ZapGoalsHome, label: "Zap Goals".to_string() } }
}
#[component]
pub fn ZapGoalsNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::ZapGoalsNew, label: "New Zap Goal".to_string() } }
}

// --- Voice, Polls, Highlights, WebBookmarks ---
#[component]
pub fn VoiceMessages() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::VoiceMessages, label: "Voice Messages".to_string() } }
}
#[component]
pub fn VoiceMessageNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::VoiceMessageNew, label: "New Voice Message".to_string() } }
}
#[component]
pub fn VoiceViewerLazy(voice_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::VoiceViewer { voice_id }, label: "Voice Message".to_string() } }
}
#[component]
pub fn Polls() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Polls, label: "Polls".to_string() } }
}
#[component]
pub fn PollNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PollNew, label: "New Poll".to_string() } }
}
#[component]
pub fn PollViewerLazy(noteid: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PollViewer { noteid }, label: "Poll".to_string() } }
}
#[component]
pub fn Highlights(source: Option<String>, tag: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Highlights { source, tag }, label: "Highlights".to_string() } }
}
#[component]
pub fn HighlightNew(
    url: Option<String>,
    quote: Option<String>,
    source_addr: Option<String>,
    source_event: Option<String>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: EXTRAS_LOADER,
            args: ExtrasChunkArgs::HighlightNew { url, quote, source_addr, source_event },
            label: "New Highlight".to_string(),
        }
    }
}
#[component]
pub fn HighlightViewerLazy(
    note_id: String,
    #[props(default = None)] prefetched_event: Option<Box<NostrEvent>>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: EXTRAS_LOADER,
            args: ExtrasChunkArgs::HighlightViewer { note_id, prefetched_event },
            label: "Highlight".to_string(),
        }
    }
}
#[component]
pub fn WebBookmarks() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::WebBookmarks, label: "Web Bookmarks".to_string() } }
}
#[component]
pub fn WebBookmarkViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::WebBookmarkViewer { naddr }, label: "Web Bookmark".to_string() } }
}

// --- Blossom, ShareIntake, DVM, Relays, Welcome, PublishQueue, Legal/About ---
#[component]
pub fn BlossomPage() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::BlossomPage, label: "Blossom".to_string() } }
}
#[component]
pub fn ShareIntake(
    id: Option<String>,
    title: Option<String>,
    text: Option<String>,
    url: Option<String>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: EXTRAS_LOADER,
            args: ExtrasChunkArgs::ShareIntake { id, title, text, url },
            label: "Share".to_string(),
        }
    }
}
#[component]
pub fn DVM() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Dvm, label: "DVM".to_string() } }
}
#[component]
pub fn RelayExplorer() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RelayExplorer, label: "Relays".to_string() } }
}
#[component]
pub fn RelayDetail(relay_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::RelayDetail { relay_id }, label: "Relay".to_string() } }
}
#[component]
pub fn PublishQueue() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::PublishQueue, label: "Publish Queue".to_string() } }
}
#[component]
pub fn Terms() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Terms, label: "Terms".to_string() } }
}
#[component]
pub fn Privacy() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Privacy, label: "Privacy".to_string() } }
}
#[component]
pub fn Cookies() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Cookies, label: "Cookies".to_string() } }
}
#[component]
pub fn Csae() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::Csae, label: "Safety Policy".to_string() } }
}
#[component]
pub fn About() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::About, label: "About".to_string() } }
}
#[component]
pub fn AboutDonate() -> Element {
    rsx! { LazyVerticalBoundary { loader: EXTRAS_LOADER, args: ExtrasChunkArgs::AboutDonate, label: "Donate".to_string() } }
}
