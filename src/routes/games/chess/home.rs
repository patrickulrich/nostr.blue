//! `/games/chess` — Decentralized Nostr Chess Lobby (Jester protocol `kind 30` + NIP-64 PGN).
//!
//! Modernized with unified `52px` frosted sticky header (`ArrowLeftIcon` → `/games`,
//! `CrownIcon`, `WotTogglePill`, Refresh via `use_stale_guard()`), live `use_relay_subscription_to`
//! streaming incoming & open challenges, and zero raw emojis.

use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, Filter, Kind, PublicKey};

use crate::components::chess::{ChallengeCard, ChessCard};
use crate::components::icons::{ArrowLeftIcon, CrownIcon, PlusIcon, RefreshIcon, SpinnerIcon};
use crate::components::WotTogglePill;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_pinned_since, use_relay_subscription_to};
use crate::routes::Route;
use crate::stores::chess::chess_config::chess_relay_urls;
use crate::stores::chess::filter_builder;
use crate::stores::chess::game_state::GameState;
use crate::stores::chess::jester::{JesterContent, JESTER_CONTENT_KIND_START};
use crate::stores::chess::lobby_state::{ActiveGame, CHESS_LOBBY};
use crate::stores::chess::state_reconstructor;
use crate::stores::chess::types::{ChessChallenge, CompletedGame, PublicGame, ViewerRole};
use crate::stores::social::wot_store;

fn resolve_display_name(pubkey: &PublicKey) -> String {
    let pk_hex = pubkey.to_hex();
    if let Some(profile) = crate::stores::profiles::get_cached_profile_tracked(&pk_hex) {
        return profile.get_display_name();
    }
    crate::utils::format::truncate_pubkey(&pk_hex)
}

#[component]
pub fn ChessHome() -> Element {
    let nav = navigator();
    let my_pubkey = crate::stores::auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .and_then(|pk| PublicKey::from_hex(&pk).ok());

    let mut wot_only = use_signal(|| false);
    let reload_trigger = use_stale_guard();
    let guard = use_stale_guard();

    // Live subscription for incoming & open Jester `kind 30` game starts
    let lobby_since = use_pinned_since("chess_lobby_live");
    let live_filter = Some(
        Filter::new()
            .kind(Kind::Custom(30))
            .since(lobby_since)
            .limit(40),
    );
    use_relay_subscription_to(live_filter, None, chess_relay_urls(), move |event| {
        let Some(content) = JesterContent::parse(&event.content) else {
            return;
        };
        if content.kind != JESTER_CONTENT_KIND_START {
            return;
        }
        let game_id = event.id;
        let challenger_pubkey = event.pubkey;
        let opponent_pubkey = event
            .tags
            .iter()
            .find(|t| t.kind() == "p")
            .and_then(|t| t.content())
            .and_then(|pk| PublicKey::from_hex(pk).ok());
        let challenger_color = match content.player_color.as_deref() {
            Some("black") => rschess::Color::Black,
            _ => rschess::Color::White,
        };
        let challenge = ChessChallenge {
            event_id: event.id,
            game_id,
            challenger_pubkey,
            opponent_pubkey,
            challenger_color,
            created_at: event.created_at.as_secs(),
        };
        let (white_pk, black_pk) = if challenger_color == rschess::Color::White {
            (challenger_pubkey, opponent_pubkey)
        } else {
            (
                opponent_pubkey.unwrap_or(challenger_pubkey),
                Some(challenger_pubkey),
            )
        };
        let pub_game = PublicGame {
            game_id,
            white_pubkey: white_pk,
            black_pubkey: black_pk,
            move_count: content.history.len(),
            last_move_at: event.created_at.as_secs(),
            is_active: opponent_pubkey.is_none() || content.history.is_empty(),
        };

        let mut lobby = CHESS_LOBBY.write();
        if !lobby.challenges.iter().any(|c| c.game_id == game_id) {
            lobby.challenges.insert(0, challenge);
        }
        if !lobby.public_games.iter().any(|g| g.game_id == game_id) {
            lobby.public_games.insert(0, pub_game);
        }
    });

    let reload_stamp = reload_trigger.track();
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&client_initialized, &reload_stamp),
        move |(ready, _tick)| {
            let my_pubkey = my_pubkey;
            if !ready {
                return;
            }
            let stamp = guard.bump();
            spawn(async move {
                CHESS_LOBBY.write().is_loading = true;

                let now = crate::platform::timestamp::now_secs();
                let open_filter = filter_builder::start_event_filter_at(now);
                let personal_filters = my_pubkey
                    .as_ref()
                    .map(|pk| filter_builder::personal_filters_at(pk, now));
                let pgn_filter = filter_builder::pgn_games_filter();

                let open_result = crate::stores::nostr_client::fetching::fetch_chess_events(
                    open_filter,
                    std::time::Duration::from_secs(10),
                )
                .await;

                let personal_result: Option<Vec<nostr::event::Event>> =
                    if let Some(filters) = personal_filters {
                        let mut all_events = vec![];
                        for f in filters {
                            if let Ok(events) =
                                crate::stores::nostr_client::fetching::fetch_chess_events(
                                    f,
                                    std::time::Duration::from_secs(10),
                                )
                                .await
                            {
                                all_events.extend(events);
                            }
                        }
                        if all_events.is_empty() {
                            None
                        } else {
                            Some(all_events)
                        }
                    } else {
                        None
                    };

                let pgn_result = crate::stores::nostr_client::fetching::fetch_chess_events(
                    pgn_filter,
                    std::time::Duration::from_secs(5),
                )
                .await
                .ok();

                if guard.is_stale(stamp) {
                    return;
                }

                let mut challenges = vec![];
                let mut public_games = vec![];
                let mut personal_game_ids: Vec<EventId> = vec![];

                if let Ok(events) = open_result {
                    for event in events {
                        let content = match JesterContent::parse(&event.content) {
                            Some(c) => c,
                            None => continue,
                        };
                        if content.kind != JESTER_CONTENT_KIND_START {
                            continue;
                        }

                        let game_id = event.id;
                        let challenger_pubkey = event.pubkey;
                        let opponent_pubkey = event
                            .tags
                            .iter()
                            .find(|t| t.kind() == "p")
                            .and_then(|t| t.content())
                            .and_then(|pk| PublicKey::from_hex(pk).ok());

                        let challenger_color = match content.player_color.as_deref() {
                            Some("black") => rschess::Color::Black,
                            _ => rschess::Color::White,
                        };

                        let challenge = ChessChallenge {
                            event_id: event.id,
                            game_id,
                            challenger_pubkey,
                            opponent_pubkey,
                            challenger_color,
                            created_at: event.created_at.as_secs(),
                        };

                        let is_my_game = my_pubkey.as_ref().is_some_and(|pk| {
                            *pk == challenger_pubkey || opponent_pubkey.as_ref() == Some(pk)
                        });

                        challenges.push(challenge);

                        let (white_pk, black_pk) = if challenger_color == rschess::Color::White {
                            (challenger_pubkey, opponent_pubkey)
                        } else {
                            (
                                opponent_pubkey.unwrap_or(challenger_pubkey),
                                Some(challenger_pubkey),
                            )
                        };

                        public_games.push(PublicGame {
                            game_id,
                            white_pubkey: white_pk,
                            black_pubkey: black_pk,
                            move_count: content.history.len(),
                            last_move_at: event.created_at.as_secs(),
                            is_active: opponent_pubkey.is_none() || content.history.is_empty(),
                        });

                        if is_my_game {
                            personal_game_ids.push(game_id);
                        }
                    }
                }

                if let Some(events) = personal_result {
                    let mut seen_ids = std::collections::HashSet::new();
                    for event in events {
                        let content = match JesterContent::parse(&event.content) {
                            Some(c) => c,
                            None => continue,
                        };
                        if content.kind != JESTER_CONTENT_KIND_START {
                            continue;
                        }

                        let game_id = event.id;
                        if personal_game_ids.contains(&game_id) || !seen_ids.insert(game_id) {
                            continue;
                        }
                        personal_game_ids.push(game_id);

                        let challenger_pubkey = event.pubkey;
                        let opponent_pubkey = event
                            .tags
                            .iter()
                            .find(|t| t.kind() == "p")
                            .and_then(|t| t.content())
                            .and_then(|pk| PublicKey::from_hex(pk).ok());

                        let challenger_color = match content.player_color.as_deref() {
                            Some("black") => rschess::Color::Black,
                            _ => rschess::Color::White,
                        };

                        challenges.push(ChessChallenge {
                            event_id: event.id,
                            game_id,
                            challenger_pubkey,
                            opponent_pubkey,
                            challenger_color,
                            created_at: event.created_at.as_secs(),
                        });
                    }
                }

                let mut active_games = vec![];
                let mut completed_games = vec![];

                if !personal_game_ids.is_empty() {
                    let filters = filter_builder::active_game_filters(&personal_game_ids);
                    let mut all_vec: Vec<nostr::event::Event> = vec![];
                    for f in filters {
                        if let Ok(events) =
                            crate::stores::nostr_client::fetching::fetch_chess_events(
                                f,
                                std::time::Duration::from_secs(10),
                            )
                            .await
                        {
                            all_vec.extend(events);
                        }
                    }

                    if !all_vec.is_empty() {
                        for game_id in &personal_game_ids {
                            let gid_hex = game_id.to_hex();
                            let game_events: Vec<_> = all_vec
                                .iter()
                                .filter(|e| {
                                    e.tags.iter().any(|t| {
                                        t.kind() == "e" && t.content() == Some(gid_hex.as_str())
                                    })
                                })
                                .cloned()
                                .collect();

                            if game_events.is_empty() {
                                continue;
                            }

                            let start_ev = state_reconstructor::find_start_event(&game_events);
                            let best_move = state_reconstructor::find_best_move_event(&game_events);

                            let Some(start_ev) = start_ev else { continue };

                            let start_content = match JesterContent::parse(&start_ev.content) {
                                Some(c) if c.kind == JESTER_CONTENT_KIND_START => c,
                                _ => continue,
                            };

                            let challenger_color = match start_content.player_color.as_deref() {
                                Some("black") => rschess::Color::Black,
                                _ => rschess::Color::White,
                            };

                            let opponent_from_ptag =
                                state_reconstructor::get_ptag_opponent(start_ev);
                            let opponent_from_move =
                                best_move.map(|e| e.pubkey).filter(|p| *p != start_ev.pubkey);
                            let opponent_pk = opponent_from_move.or(opponent_from_ptag);

                            let (white_pk, black_pk) =
                                if challenger_color == rschess::Color::White {
                                    (start_ev.pubkey, opponent_pk)
                                } else {
                                    (opponent_pk.unwrap_or(start_ev.pubkey), Some(start_ev.pubkey))
                                };

                            let move_count = best_move
                                .and_then(|e| JesterContent::parse(&e.content))
                                .map(|c| c.history.len())
                                .unwrap_or(0);

                            let result = best_move
                                .and_then(|e| JesterContent::parse(&e.content))
                                .and_then(|c| c.result);

                            let is_my_turn = {
                                let my_pk = match my_pubkey {
                                    Some(ref pk) => pk,
                                    None => continue,
                                };
                                let viewer_color = if *my_pk == white_pk {
                                    rschess::Color::White
                                } else if black_pk.as_ref() == Some(my_pk) {
                                    rschess::Color::Black
                                } else {
                                    continue;
                                };
                                let side_to_move = if move_count.is_multiple_of(2) {
                                    rschess::Color::White
                                } else {
                                    rschess::Color::Black
                                };
                                result.is_none() && viewer_color == side_to_move
                            };

                            if let Some(ref result_str) = result {
                                completed_games.push(CompletedGame {
                                    game_id: *game_id,
                                    white_pubkey: white_pk,
                                    black_pubkey: black_pk,
                                    move_count,
                                    result: result_str.clone(),
                                    last_move_at: best_move
                                        .map(|e| e.created_at.as_secs())
                                        .unwrap_or(start_ev.created_at.as_secs()),
                                    is_pgn: false,
                                });
                            } else if move_count > 0 {
                                active_games.push(ActiveGame {
                                    game_id: *game_id,
                                    start_event_id: start_ev.id,
                                    white_pubkey: white_pk,
                                    black_pubkey: black_pk,
                                    viewer_role: if my_pubkey.as_ref() == Some(&white_pk) {
                                        ViewerRole::WhitePlayer
                                    } else {
                                        ViewerRole::BlackPlayer
                                    },
                                    move_count,
                                    last_move_san: best_move
                                        .and_then(|e| JesterContent::parse(&e.content))
                                        .and_then(|c| c.mv),
                                    is_my_turn,
                                    last_move_at: best_move
                                        .map(|e| e.created_at.as_secs())
                                        .unwrap_or(start_ev.created_at.as_secs()),
                                });
                            }
                        }
                    }
                }

                if let Some(events) = pgn_result {
                    for event in events {
                        if event.kind.as_u16() != 64 {
                            continue;
                        }
                        let game_id = event.id;
                        if completed_games.iter().any(|g| g.game_id == game_id) {
                            continue;
                        }
                        let content = &event.content;
                        if content.is_empty() {
                            continue;
                        }

                        let p_tag_pk = event
                            .tags
                            .iter()
                            .find(|t| t.kind() == "p")
                            .and_then(|t| t.content())
                            .and_then(|pk| PublicKey::from_hex(pk).ok());

                        let (white_pk, black_pk, result_str, pgn_move_count) =
                            if let Ok((gs, tags)) = GameState::from_pgn(content) {
                                let result_val = tags
                                    .iter()
                                    .find(|(k, _)| k == "Result")
                                    .map(|(_, v)| v.clone());
                                let wp = p_tag_pk.unwrap_or_else(|| {
                                    PublicKey::from_hex(
                                        "0000000000000000000000000000000000000000000000000000000000000001",
                                    )
                                    .unwrap()
                                });
                                (
                                    wp,
                                    None::<PublicKey>,
                                    result_val.unwrap_or_else(|| "*".to_string()),
                                    gs.san_list().len(),
                                )
                            } else {
                                let wp = match p_tag_pk {
                                    Some(pk) => pk,
                                    None => continue,
                                };
                                (wp, None::<PublicKey>, "PGN".to_string(), 0)
                            };

                        completed_games.push(CompletedGame {
                            game_id,
                            white_pubkey: white_pk,
                            black_pubkey: black_pk,
                            move_count: pgn_move_count,
                            result: result_str,
                            last_move_at: event.created_at.as_secs(),
                            is_pgn: true,
                        });
                    }
                }

                if !guard.is_stale(stamp) {
                    let mut lobby = CHESS_LOBBY.write();
                    lobby.challenges = challenges;
                    lobby.public_games = public_games;
                    lobby.active_games = active_games;
                    lobby.completed_games = completed_games;
                    lobby.is_loading = false;
                }
            });
        },
    ));

    let challenges = CHESS_LOBBY.read().challenges.clone();
    let public_games = CHESS_LOBBY.read().public_games.clone();
    let active_games = CHESS_LOBBY.read().active_games.clone();
    let completed_games = CHESS_LOBBY.read().completed_games.clone();
    let is_loading = CHESS_LOBBY.read().is_loading;
    let filter_wot = *wot_only.read();

    rsx! {
        div { class: "min-h-screen bg-background pb-24 lg:pb-12",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-30 h-[52px] bg-background/85 backdrop-blur-md border-b border-border/60",
                div { class: "max-w-3xl mx-auto h-full px-3 sm:px-4 flex items-center gap-2.5",
                    Link {
                        to: Route::GamesHub {},
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        title: "Back to Games",
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    }
                    span { class: "w-8 h-8 rounded-xl bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                        CrownIcon { class: "w-4 h-4".to_string() }
                    }
                    h1 { class: "text-base font-bold text-foreground truncate flex-1", "Nostr Chess" }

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
                        title: "Refresh chess lobby",
                        class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                        onclick: move |_| {
                            let _ = reload_trigger.bump();
                        },
                        if is_loading {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    Link {
                        to: Route::ChessGameNew {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 bg-primary text-primary-foreground rounded-full text-xs font-semibold hover:bg-primary/90 transition shrink-0",
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        "New Game"
                    }
                }
            }

            div { class: "max-w-3xl mx-auto px-3 sm:px-4 py-6 space-y-6",
                if is_loading && challenges.is_empty() && active_games.is_empty() {
                    div { class: "flex justify-center py-8",
                        SpinnerIcon { class: "w-6 h-6 animate-spin text-primary".to_string() }
                    }
                }

                // Incoming challenges
                if let Some(pk) = my_pubkey {
                    {
                        let incoming: Vec<_> = challenges
                            .iter()
                            .filter(|c| c.is_directed_at(&pk))
                            .cloned()
                            .collect();
                        if !incoming.is_empty() {
                            rsx! {
                                div { class: "space-y-3",
                                    h2 { class: "text-sm font-semibold uppercase tracking-wider text-muted-foreground", "Incoming Challenges" }
                                    for challenge in incoming {
                                        {
                                            let game_id_hex = challenge.game_id.to_hex();
                                            let game_id_for_accept = challenge.game_id;
                                            rsx! {
                                                ChallengeCard {
                                                    challenge,
                                                    on_accept: move |_| {
                                                        if let Some(pk) = my_pubkey {
                                                            CHESS_LOBBY.write().mark_challenge_accepted(&game_id_for_accept, &pk);
                                                        }
                                                        let _ = nav.push(Route::ChessGameDetail {
                                                            game_id: game_id_hex.clone(),
                                                        });
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }

                // Active games
                if !active_games.is_empty() {
                    div { class: "space-y-3",
                        h2 { class: "text-sm font-semibold uppercase tracking-wider text-muted-foreground", "Your Active Games" }
                        div { class: "space-y-2",
                            for game in active_games {
                                {
                                    let gid = game.game_id.to_hex();
                                    let white_name = resolve_display_name(&game.white_pubkey);
                                    let black_name = game
                                        .black_pubkey
                                        .as_ref()
                                        .map(resolve_display_name)
                                        .unwrap_or_else(|| "Waiting...".to_string());
                                    let turn_label = if game.is_my_turn {
                                        "Your turn"
                                    } else {
                                        "Opponent's turn"
                                    };
                                    let move_label = format!("{} moves", game.move_count);
                                    rsx! {
                                        button {
                                            class: "w-full text-left block rounded-2xl border border-border bg-card p-3.5 hover:border-primary/40 transition cursor-pointer",
                                            onclick: {
                                                let gid = gid.clone();
                                                move |_| {
                                                    let _ = nav.push(Route::ChessGameDetail { game_id: gid.clone() });
                                                }
                                            },
                                            div { class: "flex items-center justify-between gap-2",
                                                span { class: "text-sm font-medium text-foreground truncate", "{white_name} vs {black_name}" }
                                                span { class: "text-xs text-muted-foreground shrink-0", "{move_label}" }
                                            }
                                            div { class: "flex items-center justify-between mt-1",
                                                span { class: if game.is_my_turn { "text-xs font-semibold text-primary" } else { "text-xs text-muted-foreground" },
                                                    "{turn_label}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Open challenges (WoT-filterable)
                {
                    let open: Vec<_> = challenges
                        .iter()
                        .filter(|c| c.is_open())
                        .filter(|c| my_pubkey.as_ref().is_none_or(|pk| !c.is_from(pk)))
                        .filter(|c| {
                            !filter_wot
                                || wot_store::is_known_or_trusted(&c.challenger_pubkey.to_hex())
                        })
                        .cloned()
                        .collect();
                    if !open.is_empty() {
                        rsx! {
                            div { class: "space-y-3",
                                h2 { class: "text-sm font-semibold uppercase tracking-wider text-muted-foreground", "Open Challenges" }
                                div { class: "space-y-2",
                                    for game in open {
                                        {
                                            let gid = game.game_id.to_hex();
                                            let challenger = resolve_display_name(&game.challenger_pubkey);
                                            let color_label = match game.challenger_color {
                                                rschess::Color::White => "White",
                                                rschess::Color::Black => "Black",
                                            };
                                            rsx! {
                                                button {
                                                    class: "w-full text-left block rounded-2xl border border-border bg-card p-3.5 hover:border-primary/40 transition cursor-pointer",
                                                    onclick: {
                                                        let gid = gid.clone();
                                                        let game_id = game.game_id;
                                                        move |_| {
                                                            if let Some(pk) = my_pubkey {
                                                                CHESS_LOBBY.write().mark_challenge_accepted(&game_id, &pk);
                                                            }
                                                            let _ = nav.push(Route::ChessGameDetail { game_id: gid.clone() });
                                                        }
                                                    },
                                                    div { class: "flex items-center justify-between",
                                                        span { class: "text-sm font-medium text-foreground", {challenger} }
                                                        span { class: "text-xs text-muted-foreground", "plays {color_label}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if !is_loading {
                        rsx! {
                            div { class: "rounded-2xl border border-dashed border-border bg-card/50 text-center py-8 space-y-2",
                                p { class: "text-sm font-medium text-foreground", "No open challenges right now." }
                                p { class: "text-xs text-muted-foreground", "Start a new game to invite a challenger!" }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }

                // Completed games
                if !completed_games.is_empty() {
                    div { class: "space-y-3",
                        h2 { class: "text-sm font-semibold uppercase tracking-wider text-muted-foreground", "Completed & PGN Archive" }
                        div { class: "space-y-2",
                            for game in completed_games.iter().take(20) {
                                {
                                    let gid = game.game_id.to_hex();
                                    let white_name = resolve_display_name(&game.white_pubkey);
                                    let black_name = game
                                        .black_pubkey
                                        .as_ref()
                                        .map(resolve_display_name)
                                        .unwrap_or_else(|| "Unknown".to_string());
                                    let result = game.result.clone();
                                    let is_pgn = game.is_pgn;
                                    rsx! {
                                        button {
                                            class: "w-full text-left block rounded-2xl border border-border bg-card p-3.5 hover:border-primary/40 transition cursor-pointer",
                                            onclick: {
                                                let gid = gid.clone();
                                                move |_| {
                                                    if is_pgn {
                                                        let _ = nav.push(Route::ChessPgnViewer { note_id: gid.clone() });
                                                    } else {
                                                        let _ = nav.push(Route::ChessGameDetail { game_id: gid.clone() });
                                                    }
                                                }
                                            },
                                            div { class: "flex items-center justify-between",
                                                span { class: "text-sm font-medium text-foreground", "{white_name} vs {black_name}" }
                                                span { class: "text-xs font-mono text-muted-foreground", "{result}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Recent public games
                if !public_games.is_empty() {
                    div { class: "space-y-3",
                        h2 { class: "text-sm font-semibold uppercase tracking-wider text-muted-foreground", "Recent Public Games" }
                        div { class: "grid grid-cols-1 gap-2",
                            for game in public_games.iter() {
                                ChessCard { game: game.clone() }
                            }
                        }
                    }
                }
            }
        }
    }
}
