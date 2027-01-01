//! Secondary root-crate verticals, viewers, legal pages, and settings sub-pages
//! wrapped behind 4 **disjoint** coarse `wasm-split` boundaries:
//!
//! 1. `settings_ops`: Settings sub-pages, Blossom, ShareIntake, Relay Explorer/Detail,
//!    Publish Queue, and Legal/About pages.
//! 2. `games_chess`: Games Hub/Detail/Submit and Chess (`rschess` + `nostrblue-chess`).
//! 3. `nests_sites_dvm`: Audio Nests (`nests_audio`), nSite browser/publisher, and DVM.
//! 4. `recipes_tools`: Recipes/Cook Mode, Pinboards, Workouts, Badges, Attestations,
//!    Packs, Emoji Packs, ZapGoals, Voice Messages, Polls, Highlights, WebBookmarks.
//!
//! Keeping these 4 groups strictly disjoint avoids sibling-chunk code duplication
//! under `wasm-split-cli` while keeping each individual deferred chunk lean.

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

// ============================================================================
// Chunk 1: `settings_ops`
// ============================================================================

#[derive(Clone, PartialEq)]
pub enum SettingsOpsChunkArgs {
    Settings,
    SettingsAccount,
    #[cfg(feature = "ai_chat")]
    SettingsAi,
    SettingsAppearance,
    SettingsApps,
    SettingsBlocklist,
    SettingsMessages,
    SettingsMuted,
    SettingsNotifications,
    SettingsPrivacy,
    SettingsRelays,
    SettingsSafety,
    SettingsSystem,
    SettingsTrust,
    BlossomPage,
    ShareIntake {
        id: Option<String>,
        title: Option<String>,
        text: Option<String>,
        url: Option<String>,
    },
    RelayExplorer,
    RelayDetail { relay_id: String },
    PublishQueue,
    Notifications,
    Search { q: String },
    Terms,
    Privacy,
    Cookies,
    Csae,
    About,
    AboutDonate,
}

fn render_settings_ops_chunk(args: SettingsOpsChunkArgs) -> Element {
    match args {
        SettingsOpsChunkArgs::Settings => rsx! { crate::routes::settings::Settings {} },
        SettingsOpsChunkArgs::SettingsAccount => {
            rsx! { crate::routes::settings::SettingsAccount {} }
        }
        #[cfg(feature = "ai_chat")]
        SettingsOpsChunkArgs::SettingsAi => {
            rsx! { crate::routes::settings::SettingsAi {} }
        }
        SettingsOpsChunkArgs::SettingsAppearance => {
            rsx! { crate::routes::settings::SettingsAppearance {} }
        }
        SettingsOpsChunkArgs::SettingsApps => rsx! { crate::routes::settings::SettingsApps {} },
        SettingsOpsChunkArgs::SettingsBlocklist => {
            rsx! { crate::routes::settings::SettingsBlocklist {} }
        }
        SettingsOpsChunkArgs::SettingsMessages => {
            rsx! { crate::routes::settings::SettingsMessages {} }
        }
        SettingsOpsChunkArgs::SettingsMuted => rsx! { crate::routes::settings::SettingsMuted {} },
        SettingsOpsChunkArgs::SettingsNotifications => {
            rsx! { crate::routes::settings::SettingsNotifications {} }
        }
        SettingsOpsChunkArgs::SettingsPrivacy => {
            rsx! { crate::routes::settings::SettingsPrivacy {} }
        }
        SettingsOpsChunkArgs::SettingsRelays => rsx! { crate::routes::settings::SettingsRelays {} },
        SettingsOpsChunkArgs::SettingsSafety => rsx! { crate::routes::settings::SettingsSafety {} },
        SettingsOpsChunkArgs::SettingsSystem => rsx! { crate::routes::settings::SettingsSystem {} },
        SettingsOpsChunkArgs::SettingsTrust => rsx! { crate::routes::settings::SettingsTrust {} },
        SettingsOpsChunkArgs::BlossomPage => rsx! { crate::routes::blossom::BlossomPage {} },
        SettingsOpsChunkArgs::ShareIntake {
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
        SettingsOpsChunkArgs::RelayExplorer => {
            rsx! { crate::routes::relay_explorer::RelayExplorer {} }
        }
        SettingsOpsChunkArgs::RelayDetail { relay_id } => {
            rsx! { crate::routes::relay_detail::RelayDetail { relay_id } }
        }
        SettingsOpsChunkArgs::PublishQueue => {
            rsx! { crate::routes::publish_queue::PublishQueue {} }
        }
        SettingsOpsChunkArgs::Notifications => {
            rsx! { crate::routes::notifications::Notifications {} }
        }
        SettingsOpsChunkArgs::Search { q } => {
            rsx! { crate::routes::search::Search { q } }
        }
        SettingsOpsChunkArgs::Terms => rsx! { crate::routes::terms::Terms {} },
        SettingsOpsChunkArgs::Privacy => rsx! { crate::routes::privacy::Privacy {} },
        SettingsOpsChunkArgs::Cookies => rsx! { crate::routes::cookies::Cookies {} },
        SettingsOpsChunkArgs::Csae => rsx! { crate::routes::csae::Csae {} },
        SettingsOpsChunkArgs::About => rsx! { crate::routes::about::About {} },
        SettingsOpsChunkArgs::AboutDonate => rsx! { crate::routes::about_donate::AboutDonate {} },
    }
}

crate::define_vertical_loader!(
    pub static SETTINGS_OPS_LOADER: SettingsOpsChunkArgs,
    module = "settings_ops",
    entry = render_settings_ops_chunk
);

// ============================================================================
// Chunk 2: `games_chess`
// ============================================================================

static GAMES_CHESS_INIT: Once = Once::new();

fn ensure_games_chess_initialized() {
    GAMES_CHESS_INIT.call_once(|| {
        #[cfg(feature = "chess")]
        lifecycle::register_chess_relays_provider(
            crate::stores::chess::chess_config::chess_relay_urls,
        );
    });
}

#[derive(Clone, PartialEq)]
pub enum GamesChessChunkArgs {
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
}

fn render_games_chess_chunk(args: GamesChessChunkArgs) -> Element {
    ensure_games_chess_initialized();
    match args {
        GamesChessChunkArgs::GamesHub => rsx! { crate::routes::games::GamesHub {} },
        GamesChessChunkArgs::GameDetail { naddr } => {
            rsx! { crate::routes::games::GameDetail { naddr } }
        }
        GamesChessChunkArgs::GameSubmit => rsx! { crate::routes::games::GameSubmit {} },
        #[cfg(feature = "chess")]
        GamesChessChunkArgs::ChessHome => rsx! { crate::routes::games::ChessHome {} },
        #[cfg(feature = "chess")]
        GamesChessChunkArgs::ChessGameNew => rsx! { crate::routes::games::ChessGameNew {} },
        #[cfg(feature = "chess")]
        GamesChessChunkArgs::ChessGameDetail { game_id } => {
            rsx! { crate::routes::games::ChessGameDetail { game_id } }
        }
        #[cfg(feature = "chess")]
        GamesChessChunkArgs::ChessPgnViewer { note_id } => {
            rsx! { crate::components::viewers::ChessPgnViewer { note_id } }
        }
    }
}

crate::define_vertical_loader!(
    pub static GAMES_CHESS_LOADER: GamesChessChunkArgs,
    module = "games_chess",
    entry = render_games_chess_chunk
);

// ============================================================================
// Chunk 3: `nests_sites_dvm`
// ============================================================================

static NESTS_SITES_DVM_INIT: Once = Once::new();

fn ensure_nests_sites_dvm_initialized() {
    NESTS_SITES_DVM_INIT.call_once(|| {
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
            crate::stores::dvm_store::reset_account_state();
            #[cfg(feature = "nests")]
            crate::stores::nest_room_store::reset();
        });
    });
}

#[derive(Clone, PartialEq)]
pub enum NestsSitesDvmChunkArgs {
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
    SitesHome,
    SiteNew,
    SiteBrowser { address: String },
    Dvm,
}

fn render_nests_sites_dvm_chunk(args: NestsSitesDvmChunkArgs) -> Element {
    ensure_nests_sites_dvm_initialized();
    match args {
        #[cfg(feature = "nests")]
        NestsSitesDvmChunkArgs::NestsHome => rsx! { crate::routes::nests::NestsHome {} },
        #[cfg(feature = "nests")]
        NestsSitesDvmChunkArgs::NestCreate { naddr } => {
            rsx! { crate::routes::nests::NestCreate { naddr } }
        }
        #[cfg(feature = "nests")]
        NestsSitesDvmChunkArgs::NestServers => rsx! { crate::routes::nests::NestServers {} },
        #[cfg(feature = "nests")]
        NestsSitesDvmChunkArgs::NestViewer { naddr } => {
            rsx! { crate::components::viewers::NestViewer { naddr } }
        }
        #[cfg(feature = "nests")]
        NestsSitesDvmChunkArgs::NestMiniBar => rsx! { crate::components::nests::NestMiniBar {} },
        #[cfg(feature = "nests")]
        NestsSitesDvmChunkArgs::NestSessionHost => {
            rsx! { crate::components::nests::NestSessionHost {} }
        }
        NestsSitesDvmChunkArgs::SitesHome => rsx! { crate::routes::sites::SitesHome {} },
        NestsSitesDvmChunkArgs::SiteNew => rsx! { crate::routes::sites::SiteNew {} },
        NestsSitesDvmChunkArgs::SiteBrowser { address } => {
            rsx! { crate::routes::sites::SiteBrowser { address } }
        }
        NestsSitesDvmChunkArgs::Dvm => rsx! { crate::routes::dvm::DVM {} },
    }
}

crate::define_vertical_loader!(
    pub static NESTS_SITES_DVM_LOADER: NestsSitesDvmChunkArgs,
    module = "nests_sites_dvm",
    entry = render_nests_sites_dvm_chunk
);

// ============================================================================
// Chunk 4: `recipes_tools`
// ============================================================================

static RECIPES_TOOLS_INIT: Once = Once::new();

fn ensure_recipes_tools_initialized() {
    RECIPES_TOOLS_INIT.call_once(|| {
        lifecycle::register_vertical_signal_reset_hook(|| {
            crate::stores::webbookmarks::reset();
            crate::stores::fitness_store::reset_account_state();
            crate::stores::recipe_store::clear_cache();
            crate::stores::kitchen_store::clear_kitchen_state();
            crate::stores::social::pin_boards_store::clear_cache();
            crate::routes::photos::loader::reset_photos_feed_session();
        });
    });
}

#[derive(Clone, PartialEq)]
pub enum RecipesToolsChunkArgs {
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
    // Pinboards
    PinBoardsHome,
    PinBoardNew,
    PinNew,
    UserPins,
    PinBoardEdit { naddr: String },
    PinboardViewer { naddr: String },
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
    RecipeCardFromEvent { event: Box<NostrEvent>, naddr: String },
    PinBoardCardFromEvent { event: Box<NostrEvent>, naddr: String },
    DinnerPartyMenuSection {
        event_coordinate: String,
        event_author: String,
        event_kind: u16,
        event_d_tag: String,
    },
    LiveStreamRecipePanel { coord: String },
    Bookmarks,
    Lists,
    ListsQuietFollows,
    ListDetail { identifier: String },
    Photos,
    PhotoNew,
    StoryNew,
}

fn render_recipes_tools_chunk(args: RecipesToolsChunkArgs) -> Element {
    ensure_recipes_tools_initialized();
    match args {
        // Recipes
        RecipesToolsChunkArgs::RecipesHome => rsx! { crate::routes::recipes::RecipesHome {} },
        RecipesToolsChunkArgs::RecipesAll => rsx! { crate::routes::recipes::RecipesAll {} },
        RecipesToolsChunkArgs::RecipeKitchen => rsx! { crate::routes::recipes::RecipeKitchen {} },
        RecipesToolsChunkArgs::RecipeCookMode { naddr } => {
            rsx! { crate::routes::recipes::RecipeCookMode { naddr } }
        }
        RecipesToolsChunkArgs::RecipeNew => rsx! { crate::routes::recipes::RecipeNew {} },
        RecipesToolsChunkArgs::RecipeFork { naddr } => {
            rsx! { crate::routes::recipes::RecipeFork { naddr } }
        }
        RecipesToolsChunkArgs::RecipesByTag { tag } => {
            rsx! { crate::routes::recipes::RecipesByTag { tag } }
        }
        RecipesToolsChunkArgs::RecipeChef { npub } => {
            rsx! { crate::routes::recipes::RecipeChef { npub } }
        }
        RecipesToolsChunkArgs::RecipeViewer { naddr } => {
            rsx! { crate::components::viewers::RecipeViewer { naddr } }
        }
        // Pinboards
        RecipesToolsChunkArgs::PinBoardsHome => rsx! { crate::routes::pin::PinBoardsHome {} },
        RecipesToolsChunkArgs::PinBoardNew => rsx! { crate::routes::pin::PinBoardNew {} },
        RecipesToolsChunkArgs::PinNew => rsx! { crate::routes::pin::PinNew {} },
        RecipesToolsChunkArgs::UserPins => rsx! { crate::routes::pin::UserPins {} },
        RecipesToolsChunkArgs::PinBoardEdit { naddr } => {
            rsx! { crate::routes::pin::PinBoardEdit { naddr } }
        }
        RecipesToolsChunkArgs::PinboardViewer { naddr } => {
            rsx! { crate::components::viewers::PinboardViewer { naddr } }
        }
        // Workouts
        RecipesToolsChunkArgs::Workouts => rsx! { crate::routes::workouts::WorkoutsHome {} },
        RecipesToolsChunkArgs::WorkoutNew => rsx! { crate::routes::workouts::WorkoutNew {} },
        RecipesToolsChunkArgs::WorkoutDetail { note_id } => {
            rsx! { crate::routes::workouts::WorkoutDetail { note_id } }
        }
        RecipesToolsChunkArgs::WorkoutViewer { note_id } => {
            rsx! { crate::components::viewers::WorkoutViewer { note_id } }
        }
        RecipesToolsChunkArgs::ExerciseTemplateViewer { naddr } => {
            rsx! { crate::components::viewers::ExerciseTemplateViewer { naddr } }
        }
        // Badges, Attestations, Packs, EmojiPack, ZapGoals
        RecipesToolsChunkArgs::BadgesHome => rsx! { crate::routes::badges::BadgesHome {} },
        RecipesToolsChunkArgs::BadgeNew { edit } => {
            rsx! { crate::routes::badges::BadgeNew { edit } }
        }
        RecipesToolsChunkArgs::BadgeViewer { naddr } => {
            rsx! { crate::components::viewers::BadgeViewer { naddr } }
        }
        RecipesToolsChunkArgs::Attestations { author } => {
            rsx! { crate::routes::attestations::Attestations { author } }
        }
        RecipesToolsChunkArgs::AttestationViewer { naddr } => {
            rsx! { crate::components::viewers::AttestationViewer { naddr } }
        }
        RecipesToolsChunkArgs::PacksHome => rsx! { crate::routes::packs::PacksHome {} },
        RecipesToolsChunkArgs::PackNew => rsx! { crate::routes::packs::PackNew {} },
        RecipesToolsChunkArgs::PackViewer { naddr } => {
            rsx! { crate::components::viewers::PackViewer { naddr } }
        }
        RecipesToolsChunkArgs::EmojiPackViewer { naddr } => {
            rsx! { crate::components::viewers::EmojiPackViewer { naddr } }
        }
        RecipesToolsChunkArgs::ZapGoalsHome => rsx! { crate::routes::zapgoals::ZapGoalsHome {} },
        RecipesToolsChunkArgs::ZapGoalsNew => rsx! { crate::routes::zapgoals::ZapGoalsNew {} },
        // Voice, Polls, Highlights, WebBookmarks
        RecipesToolsChunkArgs::VoiceMessages => rsx! { crate::routes::voice::VoiceMessages {} },
        RecipesToolsChunkArgs::VoiceMessageNew => {
            rsx! { crate::routes::voice::VoiceMessageNew {} }
        }
        RecipesToolsChunkArgs::VoiceViewer { voice_id } => {
            rsx! { crate::components::viewers::VoiceViewer { voice_id } }
        }
        RecipesToolsChunkArgs::Polls => rsx! { crate::routes::polls::Polls {} },
        RecipesToolsChunkArgs::PollNew => rsx! { crate::routes::polls::PollNew {} },
        RecipesToolsChunkArgs::PollViewer { noteid } => {
            rsx! { crate::components::viewers::PollViewer { noteid } }
        }
        RecipesToolsChunkArgs::Highlights { source, tag } => {
            rsx! { crate::routes::highlights::Highlights { source, tag } }
        }
        RecipesToolsChunkArgs::HighlightNew {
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
        RecipesToolsChunkArgs::HighlightViewer {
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
        RecipesToolsChunkArgs::WebBookmarks => {
            rsx! { crate::routes::webbookmarks::WebBookmarks {} }
        }
        RecipesToolsChunkArgs::WebBookmarkViewer { naddr } => {
            rsx! { crate::components::viewers::WebBookmarkViewer { naddr: Some(naddr) } }
        }
        RecipesToolsChunkArgs::RecipeCardFromEvent { event, naddr } => {
            let metadata = crate::utils::recipe::extract_metadata(&event);
            let identifier = metadata
                .identifier
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| event.id.to_hex());
            let a_tag = format!("30023:{}:{}", event.pubkey.to_hex(), identifier);
            let recipe = crate::stores::recipe_store::CachedRecipe {
                event: *event,
                metadata,
                parsed: None,
                naddr,
                a_tag,
            };
            rsx! { crate::components::recipe::card::RecipeCard { recipe } }
        }
        RecipesToolsChunkArgs::PinBoardCardFromEvent { event, naddr } => {
            if let Some(board) =
                crate::stores::pin_boards_store::parse_pinboard_event(&event, None)
            {
                rsx! { crate::components::board::card::PinBoardCardCompact { board } }
            } else {
                rsx! {
                    Link {
                        to: crate::routes::Route::PinBoardDetail { naddr },
                        class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                        "View Pinboard"
                    }
                }
            }
        }
        RecipesToolsChunkArgs::DinnerPartyMenuSection {
            event_coordinate,
            event_author,
            event_kind,
            event_d_tag,
        } => {
            rsx! {
                crate::components::recipe::DinnerPartyMenuSection {
                    event_coordinate,
                    event_author,
                    event_kind,
                    event_d_tag,
                }
            }
        }
        RecipesToolsChunkArgs::LiveStreamRecipePanel { coord } => {
            rsx! { LiveStreamRecipePanelInner { coord } }
        }
        RecipesToolsChunkArgs::Bookmarks => rsx! { crate::routes::bookmarks::Bookmarks {} },
        RecipesToolsChunkArgs::Lists => rsx! { crate::routes::lists::Lists {} },
        RecipesToolsChunkArgs::ListsQuietFollows => {
            rsx! { crate::routes::lists::ListsQuietFollows {} }
        }
        RecipesToolsChunkArgs::ListDetail { identifier } => {
            rsx! { crate::routes::list_detail::ListDetail { identifier } }
        }
        RecipesToolsChunkArgs::Photos => rsx! { crate::routes::photos::Photos {} },
        RecipesToolsChunkArgs::PhotoNew => rsx! { crate::routes::photo_new::PhotoNew {} },
        RecipesToolsChunkArgs::StoryNew => rsx! { crate::routes::story_new::StoryNew {} },
    }
}

#[component]
fn LiveStreamRecipePanelInner(coord: String) -> Element {
    let mut recipe = use_signal(|| None::<crate::stores::recipe_store::CachedRecipe>);
    let mut loading = use_signal(|| true);
    let mut checked = use_signal(Vec::<usize>::new);
    let guard = crate::hooks::use_stale_guard();

    use_effect(use_reactive(&coord, move |c| {
        if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            let naddr = nostr::nips::nip01::Coordinate::parse(&c)
                .ok()
                .and_then(|co| nostr::nips::nip19::ToBech32::to_bech32(&co).ok())
                .unwrap_or(c);
            if let Ok(found) = crate::stores::recipe_store::fetch_recipe_by_naddr(&naddr).await
                && !guard.is_stale(stamp)
            {
                recipe.set(found);
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    if *loading.read() {
        return rsx! {
            div { class: "h-28 rounded-xl bg-muted animate-pulse" }
        };
    }

    let Some(ref r) = *recipe.read() else {
        return rsx! {
            p { class: "text-xs text-muted-foreground py-4", "Attached recipe could not be loaded." }
        };
    };

    let parsed = r.parsed.clone().unwrap_or_else(|| {
        nostrblue_protocol::recipes::recipe::parse_recipe_lenient(&r.event.content)
    });

    rsx! {
        div { class: "space-y-4 rounded-xl border border-border/80 bg-card p-4",
            div { class: "flex items-center justify-between gap-2",
                h3 { class: "text-sm font-bold text-foreground truncate", "{r.metadata.title}" }
                Link {
                    to: crate::routes::Route::RecipeDetail { naddr: r.naddr.clone() },
                    class: "text-xs font-semibold text-primary hover:underline shrink-0",
                    "Full Recipe →"
                }
            }
            div { class: "grid sm:grid-cols-2 gap-4",
                div { class: "space-y-1.5",
                    p { class: "text-[11px] font-bold uppercase tracking-wide text-muted-foreground",
                        "Ingredients"
                    }
                    ul { class: "space-y-1.5 text-xs",
                        for (idx, ing) in parsed.ingredients.iter().enumerate() {
                            if let Some(sub) = ing.strip_prefix("### ") {
                                li { key: "lr-sub-{idx}", class: "font-bold text-primary pt-1", "{sub}" }
                            } else {
                                {
                                    let is_checked = checked.read().contains(&idx);
                                    rsx! {
                                        li { key: "lr-ing-{idx}", class: "flex items-start gap-2",
                                            input {
                                                r#type: "checkbox",
                                                checked: is_checked,
                                                onchange: move |_| {
                                                    let mut list = checked.write();
                                                    if list.contains(&idx) {
                                                        list.retain(|&x| x != idx);
                                                    } else {
                                                        list.push(idx);
                                                    }
                                                },
                                            }
                                            span { class: if is_checked { "line-through text-muted-foreground" } else { "text-foreground" },
                                                "{ing}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-1.5",
                    p { class: "text-[11px] font-bold uppercase tracking-wide text-muted-foreground",
                        "Steps"
                    }
                    ol { class: "space-y-2 text-xs text-foreground/90 list-decimal list-inside",
                        for (idx, step) in parsed.directions.iter().filter(|d| !d.starts_with("### ")).enumerate() {
                            li { key: "lr-dir-{idx}", "{step}" }
                        }
                    }
                }
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static RECIPES_TOOLS_LOADER: RecipesToolsChunkArgs,
    module = "recipes_tools",
    entry = render_recipes_tools_chunk
);

#[cfg(test)]
pub fn ensure_extras_chunk_initialized_for_test() {
    ensure_games_chess_initialized();
    ensure_nests_sites_dvm_initialized();
    ensure_recipes_tools_initialized();
}

// --- Settings & Ops ---
#[component]
pub fn Settings() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Settings, label: "Settings".to_string() } }
}
#[component]
pub fn SettingsAccount() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsAccount, label: "Account Settings".to_string() } }
}
#[component]
pub fn SettingsAppearance() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsAppearance, label: "Appearance".to_string() } }
}
#[component]
pub fn SettingsApps() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsApps, label: "Apps Settings".to_string() } }
}
#[component]
pub fn SettingsBlocklist() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsBlocklist, label: "Blocklist".to_string() } }
}
#[component]
pub fn SettingsMessages() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsMessages, label: "Messages Settings".to_string() } }
}
#[component]
pub fn SettingsMuted() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsMuted, label: "Muted".to_string() } }
}
#[component]
pub fn SettingsNotifications() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsNotifications, label: "Notification Settings".to_string() } }
}
#[component]
pub fn SettingsPrivacy() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsPrivacy, label: "Privacy Settings".to_string() } }
}
#[component]
pub fn SettingsRelays() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsRelays, label: "Relay Settings".to_string() } }
}
#[component]
pub fn SettingsSafety() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsSafety, label: "Safety Settings".to_string() } }
}
#[component]
pub fn SettingsSystem() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsSystem, label: "System Settings".to_string() } }
}
#[component]
pub fn SettingsTrust() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsTrust, label: "Trust Settings".to_string() } }
}
#[component]
pub fn BlossomPage() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::BlossomPage, label: "Blossom".to_string() } }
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
            loader: SETTINGS_OPS_LOADER,
            args: SettingsOpsChunkArgs::ShareIntake { id, title, text, url },
            label: "Share".to_string(),
        }
    }
}
#[component]
pub fn RelayExplorer() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::RelayExplorer, label: "Relays".to_string() } }
}
#[component]
pub fn RelayDetail(relay_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::RelayDetail { relay_id }, label: "Relay".to_string() } }
}
#[component]
pub fn PublishQueue() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::PublishQueue, label: "Publish Queue".to_string() } }
}
#[component]
pub fn Notifications() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Notifications, label: "Notifications".to_string() } }
}
#[component]
pub fn Search(q: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Search { q }, label: "Search".to_string() } }
}
#[component]
pub fn Terms() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Terms, label: "Terms".to_string() } }
}
#[component]
pub fn Privacy() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Privacy, label: "Privacy".to_string() } }
}
#[component]
pub fn Cookies() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Cookies, label: "Cookies".to_string() } }
}
#[component]
pub fn Csae() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::Csae, label: "Safety Policy".to_string() } }
}
#[component]
pub fn About() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::About, label: "About".to_string() } }
}
#[component]
pub fn AboutDonate() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::AboutDonate, label: "Donate".to_string() } }
}

// --- Games & Chess ---
#[component]
pub fn GamesHub() -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::GamesHub, label: "Games".to_string() } }
}
#[component]
pub fn GameDetail(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::GameDetail { naddr }, label: "Game".to_string() } }
}
#[component]
pub fn GameSubmit() -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::GameSubmit, label: "Submit Game".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::ChessHome, label: "Chess".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessGameNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::ChessGameNew, label: "New Chess Game".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessGameDetail(game_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::ChessGameDetail { game_id }, label: "Chess Game".to_string() } }
}
#[cfg(feature = "chess")]
#[component]
pub fn ChessPgnViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: GAMES_CHESS_LOADER, args: GamesChessChunkArgs::ChessPgnViewer { note_id }, label: "Chess Game".to_string() } }
}

// --- Nests, Sites & DVM ---
#[cfg(feature = "nests")]
#[component]
pub fn NestsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::NestsHome, label: "Nests".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestCreate(naddr: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::NestCreate { naddr }, label: "Create Nest".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestServers() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::NestServers, label: "Nest Servers".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::NestViewer { naddr }, label: "Nest".to_string() } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestMiniBarLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::NestMiniBar, label: "Nest".to_string(), compact: true } }
}
#[cfg(feature = "nests")]
#[component]
pub fn NestSessionHostLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::NestSessionHost, label: "Nest".to_string(), compact: true } }
}
#[component]
pub fn SitesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::SitesHome, label: "Sites".to_string() } }
}
#[component]
pub fn SiteNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::SiteNew, label: "Publish Site".to_string() } }
}
#[component]
pub fn SiteBrowser(address: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::SiteBrowser { address }, label: "Site".to_string() } }
}
#[component]
pub fn DVM() -> Element {
    rsx! { LazyVerticalBoundary { loader: NESTS_SITES_DVM_LOADER, args: NestsSitesDvmChunkArgs::Dvm, label: "DVM".to_string() } }
}

// --- Recipes, Pinboards, Workouts & Social Tools ---
#[component]
pub fn RecipesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipesHome, label: "Recipes".to_string() } }
}
#[component]
pub fn RecipesAll() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipesAll, label: "All Recipes".to_string() } }
}
#[component]
pub fn RecipeKitchen() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeKitchen, label: "Kitchen".to_string() } }
}
#[component]
pub fn RecipeCookMode(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeCookMode { naddr }, label: "Cook Mode".to_string() } }
}
#[component]
pub fn RecipeNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeNew, label: "New Recipe".to_string() } }
}
#[component]
pub fn RecipeFork(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeFork { naddr }, label: "Fork Recipe".to_string() } }
}
#[component]
pub fn RecipesByTag(tag: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipesByTag { tag }, label: "Recipes".to_string() } }
}
#[component]
pub fn RecipeChef(npub: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeChef { npub }, label: "Chef".to_string() } }
}
#[component]
pub fn RecipeViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeViewer { naddr }, label: "Recipe".to_string() } }
}
#[component]
pub fn PinBoardsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PinBoardsHome, label: "Pinboards".to_string() } }
}
#[component]
pub fn PinBoardNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PinBoardNew, label: "New Pinboard".to_string() } }
}
#[component]
pub fn PinNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PinNew, label: "New Pin".to_string() } }
}
#[component]
pub fn UserPins() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::UserPins, label: "Pins".to_string() } }
}
#[component]
pub fn PinBoardEdit(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PinBoardEdit { naddr }, label: "Edit Pinboard".to_string() } }
}
#[component]
pub fn PinboardViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PinboardViewer { naddr }, label: "Pinboard".to_string() } }
}
#[component]
pub fn Workouts() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Workouts, label: "Workouts".to_string() } }
}
#[component]
pub fn WorkoutNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::WorkoutNew, label: "New Workout".to_string() } }
}
#[component]
pub fn WorkoutDetail(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::WorkoutDetail { note_id }, label: "Workout".to_string() } }
}
#[component]
pub fn WorkoutViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::WorkoutViewer { note_id }, label: "Workout".to_string() } }
}
#[component]
pub fn ExerciseTemplateViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::ExerciseTemplateViewer { naddr }, label: "Exercise".to_string() } }
}
#[component]
pub fn BadgesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::BadgesHome, label: "Badges".to_string() } }
}
#[component]
pub fn BadgeNew(edit: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::BadgeNew { edit }, label: "New Badge".to_string() } }
}
#[component]
pub fn BadgeViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::BadgeViewer { naddr }, label: "Badge".to_string() } }
}
#[component]
pub fn Attestations(author: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Attestations { author }, label: "Attestations".to_string() } }
}
#[component]
pub fn AttestationViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::AttestationViewer { naddr }, label: "Attestation".to_string() } }
}
#[component]
pub fn PacksHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PacksHome, label: "Packs".to_string() } }
}
#[component]
pub fn PackNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PackNew, label: "New Pack".to_string() } }
}
#[component]
pub fn PackViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PackViewer { naddr }, label: "Pack".to_string() } }
}
#[component]
pub fn EmojiPackViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::EmojiPackViewer { naddr }, label: "Emoji Pack".to_string() } }
}
#[component]
pub fn ZapGoalsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::ZapGoalsHome, label: "Zap Goals".to_string() } }
}
#[component]
pub fn ZapGoalsNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::ZapGoalsNew, label: "New Zap Goal".to_string() } }
}
#[component]
pub fn VoiceMessages() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::VoiceMessages, label: "Voice Messages".to_string() } }
}
#[component]
pub fn VoiceMessageNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::VoiceMessageNew, label: "New Voice Message".to_string() } }
}
#[component]
pub fn VoiceViewerLazy(voice_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::VoiceViewer { voice_id }, label: "Voice Message".to_string() } }
}
#[component]
pub fn Polls() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Polls, label: "Polls".to_string() } }
}
#[component]
pub fn PollNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PollNew, label: "New Poll".to_string() } }
}
#[component]
pub fn PollViewerLazy(noteid: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PollViewer { noteid }, label: "Poll".to_string() } }
}
#[component]
pub fn Highlights(source: Option<String>, tag: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Highlights { source, tag }, label: "Highlights".to_string() } }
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
            loader: RECIPES_TOOLS_LOADER,
            args: RecipesToolsChunkArgs::HighlightNew { url, quote, source_addr, source_event },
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
            loader: RECIPES_TOOLS_LOADER,
            args: RecipesToolsChunkArgs::HighlightViewer { note_id, prefetched_event },
            label: "Highlight".to_string(),
        }
    }
}
#[component]
pub fn WebBookmarks() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::WebBookmarks, label: "Web Bookmarks".to_string() } }
}
#[component]
pub fn WebBookmarkViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::WebBookmarkViewer { naddr }, label: "Web Bookmark".to_string() } }
}
#[component]
pub fn RecipeCardFromEventLazy(event: Box<NostrEvent>, naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::RecipeCardFromEvent { event, naddr }, label: "Recipe".to_string(), compact: true } }
}
#[component]
pub fn PinBoardCardFromEventLazy(event: Box<NostrEvent>, naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PinBoardCardFromEvent { event, naddr }, label: "Pinboard".to_string(), compact: true } }
}
#[component]
pub fn DinnerPartyMenuSectionLazy(
    event_coordinate: String,
    event_author: String,
    event_kind: u16,
    event_d_tag: String,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: RECIPES_TOOLS_LOADER,
            args: RecipesToolsChunkArgs::DinnerPartyMenuSection {
                event_coordinate,
                event_author,
                event_kind,
                event_d_tag,
            },
            label: "Menu".to_string(),
            compact: true,
        }
    }
}
#[component]
pub fn LiveStreamRecipePanelLazy(coord: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: RECIPES_TOOLS_LOADER,
            args: RecipesToolsChunkArgs::LiveStreamRecipePanel { coord },
            label: "Recipe".to_string(),
            compact: true,
        }
    }
}
#[cfg(feature = "ai_chat")]
#[component]
pub fn SettingsAi() -> Element {
    rsx! { LazyVerticalBoundary { loader: SETTINGS_OPS_LOADER, args: SettingsOpsChunkArgs::SettingsAi, label: "AI Settings".to_string() } }
}
#[component]
pub fn Bookmarks() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Bookmarks, label: "Bookmarks".to_string() } }
}
#[component]
pub fn Lists() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Lists, label: "Lists".to_string() } }
}
#[component]
pub fn ListsQuietFollows() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::ListsQuietFollows, label: "Quiet Follows".to_string() } }
}
#[component]
pub fn ListDetail(identifier: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::ListDetail { identifier }, label: "List".to_string() } }
}
#[component]
pub fn Photos() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::Photos, label: "Photos".to_string() } }
}
#[component]
pub fn PhotoNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::PhotoNew, label: "New Photo".to_string() } }
}
#[component]
pub fn StoryNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: RECIPES_TOOLS_LOADER, args: RecipesToolsChunkArgs::StoryNew, label: "New Story".to_string() } }
}
