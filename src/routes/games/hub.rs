//! `/games` — Gamestr-Aligned Nostr Games Hub & Arcade Directory (zero NIP-82).
//!
//! Features:
//! - Unified `52px` frosted sticky header (`MobileMenuAvatarTrigger`, `GamepadIcon`,
//!   inline search, `WotTogglePill`, Refresh, `+ Submit Game`)
//! - Live High-Score Ticker (`ScoreTicker` — live Gamestr `30762` & NIP-133 `33334`)
//! - 5 Gamestr-aligned tabs: `Arcade`, `Leaderboards`, `Live Feed`, `Built-in & Instant`, `My Profile`
//! - 1-click **"Play in App"** inside nostr.blue's sandboxed NIP-5A/5D host +
//!   1-click **"Pin to Fast Pass"** for instant sidebar & Fast Pass access.

use std::time::Duration;

use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::games::{GameListing, GamePlayTarget, GAME_GENRES};
use nostrblue_protocol::nsite::parse_address_param;

use super::leaderboard_table::LeaderboardTable;
use super::score_ticker::ScoreTicker;
#[cfg(feature = "chess")]
use crate::components::icons::CrownIcon;
use crate::components::icons::{
    AwardIcon, CheckCircleIcon, ExternalLinkIcon, GamepadIcon, PinIcon, PlayIcon,
    PlusIcon, RadioIcon, RefreshIcon, SearchIcon, SparklesIcon, SpinnerIcon, StarIcon, UserIcon,
};
use crate::components::{LiveStreamCard, ResilientImage, WotTogglePill};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::games::{
    compute_player_stats, fetch_games_catalog, fetch_gaming_live_streams, fetch_recent_scores,
    get_endorsement_count, list_all_game_listings, GAMES_LOADING, GAMING_LIVE_STREAMS,
    RECENT_HIGH_SCORES,
};
use crate::stores::nsite::{fetch_manifest, is_site_pinned};
use crate::stores::sidebar_store::{pin_nsite_to_fast_pass, unpin_nsite_from_fast_pass};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::format_relative_time_or;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GamesTab {
    Arcade,
    Leaderboards,
    LiveFeed,
    BuiltInInstant,
    MyProfile,
}

#[component]
pub fn GamesHub() -> Element {
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let user_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();

    let mut active_tab = use_signal(|| GamesTab::Arcade);
    let mut selected_genre = use_signal(|| "All".to_string());
    let mut search_query = use_signal(String::new);
    let mut wot_only = use_signal(|| false);

    let reload_trigger = use_stale_guard();
    let guard = use_stale_guard();

    let reload_stamp = reload_trigger.track();
    use_effect(use_reactive(
        (&client_initialized, &reload_stamp),
        move |(ready, _tick)| {
            if !ready {
                return;
            }
            let stamp = guard.bump();
            spawn(async move {
                let _ = fetch_games_catalog().await;
                if guard.is_stale(stamp) {
                    return;
                }
                let _ = fetch_recent_scores(80).await;
                if guard.is_stale(stamp) {
                    return;
                }
                let _ = fetch_gaming_live_streams().await;
            });
        },
    ));

    let loading = *GAMES_LOADING.read();
    let all_listings = list_all_game_listings();
    let recent_scores = RECENT_HIGH_SCORES.read().clone();
    let gaming_streams = GAMING_LIVE_STREAMS.read().clone();
    let q = search_query.read().clone();
    let genre = selected_genre.read().clone();
    let filter_wot = *wot_only.read();

    let filtered_listings: Vec<GameListing> = all_listings
        .iter()
        .filter(|g| g.matches_genre(&genre))
        .filter(|g| g.matches_query(&q))
        .filter(|g| !filter_wot || wot_store::is_known_or_trusted(&g.pubkey))
        .cloned()
        .collect();

    let playable_in_app: Vec<GameListing> = all_listings
        .iter()
        .filter(|g| g.nsite_address.is_some())
        .filter(|g| g.matches_query(&q))
        .cloned()
        .collect();

    let featured_in_app = playable_in_app.first().cloned();
    let tab = *active_tab.read();

    rsx! {
        div { class: "min-h-screen bg-background pb-24 lg:pb-12",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-30 h-[52px] bg-background/85 backdrop-blur-md border-b border-border/60",
                div { class: "max-w-7xl mx-auto h-full px-3 sm:px-4 flex items-center gap-2 sm:gap-3",
                    MobileMenuAvatarTrigger {}
                    div { class: "flex items-center gap-2 shrink-0",
                        span { class: "w-8 h-8 rounded-xl bg-violet-500/12 text-violet-600 dark:text-violet-400 flex items-center justify-center",
                            GamepadIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground",
                            "Games"
                        }
                    }

                    // Inline search
                    div { class: "relative flex-1 max-w-md ml-auto sm:ml-2",
                        SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                            placeholder: "Search Nostr games, genres...",
                            class: "w-full h-8 pl-8 pr-3 rounded-full bg-muted/60 border border-border/60 text-xs sm:text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        }
                    }

                    WotTogglePill {
                        active: filter_wot,
                        compact: true,
                        on_toggle: move |_| {
                            let next = !*wot_only.peek();
                            wot_only.set(next);
                        },
                    }

                    button {
                        r#type: "button",
                        title: "Refresh games & scores",
                        class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                        onclick: move |_| {
                            let _ = reload_trigger.bump();
                        },
                        if loading {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    Link {
                        to: Route::GameSubmit {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition shrink-0",
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline", "Submit Game" }
                    }
                }
            }

            // Live High-Score Ticker strip
            ScoreTicker {}

            // Tab Navigation Strip
            div { class: "border-b border-border/60 bg-background/60",
                div { class: "max-w-7xl mx-auto px-3 sm:px-4 flex items-center gap-1 overflow-x-auto scrollbar-none py-1.5",
                    GamesTabButton {
                        label: "Arcade",
                        active: tab == GamesTab::Arcade,
                        count: Some(filtered_listings.len()),
                        onclick: move |_| active_tab.set(GamesTab::Arcade),
                    }
                    GamesTabButton {
                        label: "Leaderboards",
                        active: tab == GamesTab::Leaderboards,
                        count: Some(recent_scores.len()),
                        onclick: move |_| active_tab.set(GamesTab::Leaderboards),
                    }
                    GamesTabButton {
                        label: "Live Feed",
                        active: tab == GamesTab::LiveFeed,
                        count: Some(gaming_streams.len()),
                        onclick: move |_| active_tab.set(GamesTab::LiveFeed),
                    }
                    GamesTabButton {
                        label: "Built-in & Instant",
                        active: tab == GamesTab::BuiltInInstant,
                        count: Some(playable_in_app.len() + usize::from(cfg!(feature = "chess"))),
                        onclick: move |_| active_tab.set(GamesTab::BuiltInInstant),
                    }
                    GamesTabButton {
                        label: "My Profile",
                        active: tab == GamesTab::MyProfile,
                        count: None,
                        onclick: move |_| active_tab.set(GamesTab::MyProfile),
                    }
                }
            }

            main { class: "max-w-7xl mx-auto px-3 sm:px-4 pt-5 space-y-6",
                match tab {
                    GamesTab::Arcade => rsx! {
                        // Genre chip filter row
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-1",
                            button {
                                r#type: "button",
                                class: if genre == "All" {
                                    "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                                } else {
                                    "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 cursor-pointer transition"
                                },
                                onclick: move |_| selected_genre.set("All".to_string()),
                                "All Genres"
                            }
                            for g in GAME_GENRES {
                                {
                                    let g_str = (*g).to_string();
                                    let is_active = genre.eq_ignore_ascii_case(g);
                                    rsx! {
                                        button {
                                            key: "genre-{g}",
                                            r#type: "button",
                                            class: if is_active {
                                                "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                                            } else {
                                                "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 cursor-pointer transition"
                                            },
                                            onclick: move |_| selected_genre.set(g_str.clone()),
                                            "{g}"
                                        }
                                    }
                                }
                            }
                        }

                        // Built-in & Featured In-App Quick Launch Strip
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                            // Built-in Jester Nostr Chess Card
                            {
                                #[cfg(feature = "chess")]
                                {
                                    rsx! {
                                        BuiltInChessSpotlightCard {}
                                    }
                                }
                                #[cfg(not(feature = "chess"))]
                                {
                                    rsx! {}
                                }
                            }

                            // Featured Instant Play-in-App Game Napplet
                            if let Some(ref feat) = featured_in_app {
                                FeaturedInAppGameBanner { listing: feat.clone() }
                            } else {
                                div { class: "rounded-2xl border border-border bg-gradient-to-br from-cyan-500/10 via-card to-violet-500/10 p-5 flex flex-col justify-between gap-3",
                                    div { class: "space-y-1.5",
                                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-cyan-500/15 text-cyan-600 dark:text-cyan-400",
                                            SparklesIcon { class: "w-3 h-3".to_string() }
                                            "Play-in-App Napplets"
                                        }
                                        h2 { class: "text-base font-bold text-foreground",
                                            "Launch & Pin Nostr Games Inside nostr.blue"
                                        }
                                        p { class: "text-xs text-muted-foreground leading-relaxed",
                                            "Games published as NIP-5D napplets run sandboxed with native signer support, offline caching, and 1-tap Fast Pass pinning."
                                        }
                                    }
                                    div { class: "flex items-center gap-2",
                                        Link {
                                            to: Route::SitesHome {},
                                            class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                            PlayIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Browse Sites & Napplets"
                                        }
                                        Link {
                                            to: Route::GameSubmit {},
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                            "List Your Game"
                                        }
                                    }
                                }
                            }
                        }

                        // Main Directory Grid
                        if loading && filtered_listings.is_empty() {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                for idx in 0..6 {
                                    div {
                                        key: "game-skel-{idx}",
                                        class: "rounded-2xl border border-border bg-card overflow-hidden animate-pulse",
                                        div { class: "h-36 bg-muted/60" }
                                        div { class: "p-4 space-y-2.5",
                                            div { class: "h-4 w-2/3 bg-muted rounded" }
                                            div { class: "h-3 w-full bg-muted/70 rounded" }
                                            div { class: "h-8 w-full bg-muted/60 rounded-xl mt-3" }
                                        }
                                    }
                                }
                            }
                        } else if filtered_listings.is_empty() {
                            div { class: "rounded-2xl border border-dashed border-border bg-card/50 p-10 text-center space-y-3",
                                GamepadIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto".to_string() }
                                h3 { class: "text-base font-semibold text-foreground",
                                    "No matching Nostr games found"
                                }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Try clearing your genre or Web of Trust filter, or submit a NIP-89 game listing to the directory."
                                }
                                div { class: "flex items-center justify-center gap-2 pt-1",
                                    Link {
                                        to: Route::GameSubmit {},
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Submit a Game"
                                    }
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                for listing in filtered_listings {
                                    GameDirectoryCard {
                                        key: "game-card-{listing.coordinate}",
                                        listing,
                                    }
                                }
                            }
                        }
                    },

                    GamesTab::Leaderboards => rsx! {
                        div { class: "space-y-4",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div {
                                    h2 { class: "text-base font-bold text-foreground", "Global High-Score Leaderboard" }
                                    p { class: "text-xs text-muted-foreground",
                                        "Aggregated from Gamestr (kind 30762) and NIP-133 (kind 33334) score events across Nostr relays."
                                    }
                                }
                            }
                            LeaderboardTable {
                                scores: recent_scores.clone(),
                                show_game_column: true,
                                max_rows: 100,
                            }
                        }
                    },

                    GamesTab::LiveFeed => rsx! {
                        div { class: "space-y-6",
                            section { class: "space-y-3",
                                div { class: "flex items-center gap-2",
                                    RadioIcon { class: "w-4 h-4 text-rose-500".to_string() }
                                    h2 { class: "text-base font-bold text-foreground", "#gaming Live Streams" }
                                }
                                if gaming_streams.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card/60 p-8 text-center space-y-2",
                                        RadioIcon { class: "w-7 h-7 text-muted-foreground/50 mx-auto".to_string() }
                                        p { class: "text-sm font-medium text-foreground", "No active #gaming streams right now" }
                                        p { class: "text-xs text-muted-foreground",
                                            "NIP-53 live broadcasts tagged #gaming, #chess, #speedrun, or #arcade appear here automatically."
                                        }
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                        for ev in gaming_streams.iter().take(12) {
                                            LiveStreamCard { key: "gstream-{ev.id}", event: ev.clone() }
                                        }
                                    }
                                }
                            }

                            section { class: "space-y-3",
                                div { class: "flex items-center gap-2",
                                    AwardIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                    h2 { class: "text-base font-bold text-foreground", "Latest High Scores" }
                                }
                                LeaderboardTable {
                                    scores: recent_scores.clone(),
                                    show_game_column: true,
                                    max_rows: 25,
                                }
                            }
                        }
                    },

                    GamesTab::BuiltInInstant => rsx! {
                        div { class: "space-y-5",
                            div {
                                h2 { class: "text-base font-bold text-foreground", "Built-in & Instant In-App Games" }
                                p { class: "text-xs text-muted-foreground",
                                    "Play right inside nostr.blue with native Nostr signing — pin any NIP-5D game napplet to your Fast Pass for 1-tap offline launch."
                                }
                            }

                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                {
                                    #[cfg(feature = "chess")]
                                    {
                                        rsx! { BuiltInChessSpotlightCard {} }
                                    }
                                    #[cfg(not(feature = "chess"))]
                                    {
                                        rsx! {}
                                    }
                                }

                                for listing in playable_in_app {
                                    GameDirectoryCard {
                                        key: "instant-{listing.coordinate}",
                                        listing,
                                    }
                                }
                            }
                        }
                    },

                    GamesTab::MyProfile => rsx! {
                        MyGamingProfilePanel {
                            user_pubkey: user_pubkey.clone(),
                            all_scores: recent_scores.clone(),
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn GamesTabButton(
    label: &'static str,
    active: bool,
    count: Option<usize>,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: if active {
                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 transition cursor-pointer"
            } else {
                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition cursor-pointer"
            },
            onclick: move |e| onclick.call(e),
            "{label}"
            if let Some(n) = count {
                span { class: if active { "text-[10px] opacity-85" } else { "text-[10px] text-muted-foreground" },
                    "{n}"
                }
            }
        }
    }
}

#[cfg(feature = "chess")]
#[component]
fn BuiltInChessSpotlightCard() -> Element {
    let lobby = crate::stores::chess::lobby_state::CHESS_LOBBY.read();
    let active_count = lobby.active_games.len();
    let open_count = lobby.challenges.iter().filter(|c| c.is_open()).count();

    rsx! {
        div { class: "rounded-2xl border border-border bg-gradient-to-br from-amber-500/10 via-card to-card p-5 flex flex-col justify-between gap-4",
            div { class: "flex items-start justify-between gap-3",
                div { class: "space-y-1.5",
                    span { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400",
                        CrownIcon { class: "w-3 h-3".to_string() }
                        "Built-in Native Protocol"
                    }
                    h2 { class: "text-base font-bold text-foreground", "Nostr Chess (Jester)" }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Play decentralized turn-based chess over Nostr relays with live move streaming, PGN archives, and 3-day abandonment claims."
                    }
                }
                span { class: "w-11 h-11 rounded-2xl bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                    CrownIcon { class: "w-6 h-6".to_string() }
                }
            }
            div { class: "flex flex-wrap items-center justify-between gap-2 pt-1",
                div { class: "flex items-center gap-3 text-xs text-muted-foreground",
                    span { "{active_count} active" }
                    span { "{open_count} open challenges" }
                }
                div { class: "flex items-center gap-2",
                    Link {
                        to: Route::ChessHome {},
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                        PlayIcon { class: "w-3.5 h-3.5".to_string() }
                        "Open Chess Lobby"
                    }
                    Link {
                        to: Route::ChessGameNew {},
                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        "New Game"
                    }
                }
            }
        }
    }
}

#[component]
fn FeaturedInAppGameBanner(listing: GameListing) -> Element {
    let nsite_addr = listing.nsite_address.clone().unwrap_or_default();
    let detail_naddr = listing.naddr.clone();

    rsx! {
        div { class: "rounded-2xl border border-border bg-gradient-to-br from-violet-500/10 via-card to-cyan-500/10 p-5 flex flex-col justify-between gap-4",
            div { class: "space-y-1.5",
                span { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-violet-500/15 text-violet-600 dark:text-violet-400",
                    SparklesIcon { class: "w-3 h-3".to_string() }
                    "Instant Play-in-App Napplet"
                }
                h2 { class: "text-base font-bold text-foreground truncate", "{listing.name}" }
                if let Some(ref about) = listing.about {
                    p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed", "{about}" }
                }
            }
            div { class: "flex flex-wrap items-center gap-2",
                Link {
                    to: Route::SiteBrowser { address: nsite_addr.clone() },
                    class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                    PlayIcon { class: "w-3.5 h-3.5".to_string() }
                    "Play in App"
                }
                PinGameFastPassButton { nsite_address: nsite_addr }
                Link {
                    to: Route::GameDetail { naddr: detail_naddr },
                    class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                    "Details"
                }
            }
        }
    }
}

#[component]
fn GameDirectoryCard(listing: GameListing) -> Element {
    let endorsements = get_endorsement_count(&listing.coordinate);
    let play_target = listing.play_target();
    let detail_naddr = listing.naddr.clone();
    let cover = listing.banner.clone().or_else(|| listing.picture.clone());

    rsx! {
        article { class: "rounded-2xl border border-border bg-card overflow-hidden flex flex-col justify-between hover:border-primary/40 transition shadow-xs",
            div {
                Link {
                    to: Route::GameDetail { naddr: detail_naddr.clone() },
                    class: "block relative h-36 bg-muted/50 overflow-hidden",
                    if let Some(ref img_url) = cover {
                        ResilientImage {
                            url: img_url.clone(),
                            alt: listing.name.clone(),
                            class: "w-full h-full object-cover".to_string(),
                        }
                    } else {
                        div { class: "w-full h-full bg-gradient-to-br from-violet-500/15 via-muted to-cyan-500/15 flex items-center justify-center",
                            GamepadIcon { class: "w-10 h-10 text-muted-foreground/45".to_string() }
                        }
                    }
                    if listing.nsite_address.is_some() {
                        span { class: "absolute top-2.5 left-2.5 inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-background/90 backdrop-blur-xs text-cyan-600 dark:text-cyan-400 border border-cyan-500/30",
                            SparklesIcon { class: "w-3 h-3".to_string() }
                            "Play in App"
                        }
                    }
                    if endorsements > 0 {
                        span { class: "absolute top-2.5 right-2.5 inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-background/90 backdrop-blur-xs text-amber-600 dark:text-amber-400 border border-border/70",
                            StarIcon { class: "w-3 h-3".to_string() }
                            "{endorsements}"
                        }
                    }
                }

                div { class: "p-4 space-y-2",
                    Link {
                        to: Route::GameDetail { naddr: detail_naddr.clone() },
                        class: "block group",
                        h3 { class: "text-sm font-bold text-foreground group-hover:text-primary transition truncate",
                            "{listing.name}"
                        }
                    }
                    if let Some(ref about) = listing.about {
                        p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed",
                            "{about}"
                        }
                    }
                    if !listing.genres.is_empty() {
                        div { class: "flex items-center gap-1.5 flex-wrap pt-0.5",
                            for g in listing.genres.iter().take(3) {
                                span {
                                    key: "gtag-{g}",
                                    class: "px-2 py-0.5 rounded-full text-[10px] font-medium bg-muted text-muted-foreground",
                                    "{g}"
                                }
                            }
                        }
                    }
                }
            }

            div { class: "px-4 pb-4 pt-2 flex items-center gap-2 border-t border-border/50",
                match play_target {
                    Some(GamePlayTarget::InAppNsite(addr)) => rsx! {
                        Link {
                            to: Route::SiteBrowser { address: addr.clone() },
                            class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                            PlayIcon { class: "w-3.5 h-3.5".to_string() }
                            "Play in App"
                        }
                        PinGameFastPassButton { nsite_address: addr }
                    },
                    Some(GamePlayTarget::ExternalWeb(url)) => rsx! {
                        a {
                            href: "{url}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                            "Play Web"
                        }
                    },
                    Some(GamePlayTarget::BuiltInChess) => rsx! {
                        Link {
                            to: Route::GameDetail { naddr: detail_naddr.clone() },
                            class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                            PlayIcon { class: "w-3.5 h-3.5".to_string() }
                            "Play"
                        }
                    },
                    None => rsx! {
                        Link {
                            to: Route::GameDetail { naddr: detail_naddr.clone() },
                            class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl border border-border text-xs font-medium text-foreground hover:bg-accent transition",
                            "View Game"
                        }
                    },
                }
                Link {
                    to: Route::GameDetail { naddr: detail_naddr },
                    class: "px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition shrink-0",
                    "Scores"
                }
            }
        }
    }
}

/// 1-click button to pin/unpin a NIP-5A/5D game napplet straight into Fast Pass & Sidebar.
#[component]
pub fn PinGameFastPassButton(nsite_address: String) -> Element {
    let toast = consume_toast();
    let mut busy = use_signal(|| false);
    let parsed_key = parse_address_param(&nsite_address)
        .ok()
        .map(|t| t.address_key());
    let pinned = parsed_key
        .as_deref()
        .is_some_and(is_site_pinned);

    rsx! {
        button {
            r#type: "button",
            disabled: *busy.read(),
            title: if pinned { "Unpin from Fast Pass" } else { "Pin to Fast Pass for 1-tap launch" },
            class: if pinned {
                "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-primary/40 bg-primary/10 text-primary text-xs font-semibold transition cursor-pointer shrink-0"
            } else {
                "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
            },
            onclick: move |_| {
                let addr = nsite_address.clone();
                let key_opt = parsed_key.clone();
                let currently_pinned = pinned;
                busy.set(true);
                spawn(async move {
                    if currently_pinned {
                        if let Some(key) = key_opt {
                            unpin_nsite_from_fast_pass(&key).await;
                            toast.success(
                                "Removed from Fast Pass".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(2)),
                            );
                        }
                    } else if let Ok(target) = parse_address_param(&addr) {
                        match fetch_manifest(&target).await {
                            Ok(manifest) => {
                                pin_nsite_to_fast_pass(&manifest).await;
                                toast.success(
                                    format!("Pinned {} to Fast Pass", manifest.display_title()),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                );
                            }
                            Err(e) => {
                                toast.error(
                                    format!("Could not pin game: {e}"),
                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                );
                            }
                        }
                    }
                    busy.set(false);
                });
            },
            PinIcon { class: "w-3.5 h-3.5".to_string(), filled: pinned }
        }
    }
}

#[component]
fn MyGamingProfilePanel(
    user_pubkey: Option<String>,
    all_scores: Vec<nostrblue_protocol::games::GameScore>,
) -> Element {
    let Some(pk) = user_pubkey else {
        return rsx! {
            div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                UserIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto".to_string() }
                h2 { class: "text-base font-semibold text-foreground", "Sign in to view your gaming profile" }
                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                    "Track your Gamestr & NIP-133 verified high scores, #1 leaderboard titles, and active Nostr Chess matches."
                }
            }
        };
    };

    let stats = compute_player_stats(&pk, &all_scores);

    rsx! {
        div { class: "space-y-5",
            div { class: "grid grid-cols-2 sm:grid-cols-4 gap-3",
                StatTile { label: "Scores Recorded", value: stats.total_scores.to_string() }
                StatTile { label: "Verified Scores", value: stats.verified_scores.to_string() }
                StatTile { label: "Games Played", value: stats.games_played.to_string() }
                StatTile { label: "#1 Ranks", value: stats.first_place_ranks.to_string() }
            }

            {
                #[cfg(feature = "chess")]
                {
                    let lobby = crate::stores::chess::lobby_state::CHESS_LOBBY.read();
                    let active_chess = lobby.active_games.len();
                    let done_chess = lobby.completed_games.len();
                    rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-4 flex items-center justify-between gap-3",
                            div { class: "flex items-center gap-3",
                                span { class: "w-10 h-10 rounded-xl bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center",
                                    CrownIcon { class: "w-5 h-5".to_string() }
                                }
                                div {
                                    h3 { class: "text-sm font-semibold text-foreground", "Nostr Chess Record" }
                                    p { class: "text-xs text-muted-foreground",
                                        "{active_chess} active matches · {done_chess} archived games"
                                    }
                                }
                            }
                            Link {
                                to: Route::ChessHome {},
                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition",
                                "Open Lobby"
                            }
                        }
                    }
                }
                #[cfg(not(feature = "chess"))]
                {
                    rsx! {}
                }
            }

            div { class: "rounded-2xl border border-border bg-card overflow-hidden",
                div { class: "px-4 py-3 border-b border-border/70 flex items-center gap-2",
                    AwardIcon { class: "w-4 h-4 text-amber-500".to_string() }
                    h3 { class: "text-sm font-semibold text-foreground", "Your Recent High Scores" }
                }
                if stats.recent_scores.is_empty() {
                    div { class: "p-8 text-center text-xs text-muted-foreground",
                        "Play any Gamestr-compatible or NIP-5D game to start recording verifiable Nostr scores."
                    }
                } else {
                    div { class: "divide-y divide-border/60",
                        for score in stats.recent_scores {
                            {
                                let rel = format_relative_time_or(score.created_at, "just now");
                                rsx! {
                                    div {
                                        key: "my-score-{score.event_id}",
                                        class: "px-4 py-2.5 flex items-center justify-between gap-3",
                                        div { class: "min-w-0",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "text-sm font-medium text-foreground truncate", "{score.game_name}" }
                                                if score.verified_developer {
                                                    CheckCircleIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                                }
                                            }
                                            p { class: "text-[11px] text-muted-foreground", "{rel}" }
                                        }
                                        span { class: "font-mono font-bold text-sm text-primary shrink-0",
                                            "{score.score_display}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn StatTile(label: &'static str, value: String) -> Element {
    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-4 space-y-1",
            p { class: "text-[11px] font-medium text-muted-foreground", "{label}" }
            p { class: "text-2xl font-bold tracking-tight text-foreground font-mono", "{value}" }
        }
    }
}
