//! `/games/chess/:game_id` — Live Jester Nostr Chess Match View.
//!
//! Modernized with unified `52px` frosted sticky header, targeted
//! `use_relay_subscription_to` on `chess_relay_urls()`, `use_stale_guard()`,
//! semantic status styling, and 3-day Abandonment Victory claim.

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use dioxus::core::Task;
use nostr_sdk::prelude::{EventId, PublicKey};

use crate::components::chess::ChessBoard;
use crate::components::icons::{ArrowLeftIcon, AwardIcon, CrownIcon, SpinnerIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_pinned_since, use_relay_subscription_to};
use crate::routes::Route;
use crate::stores::chess::chess_config::chess_relay_urls;
use crate::stores::chess::game_state::GameState;
use crate::stores::chess::jester::JesterContent;
use crate::stores::chess::types::ViewerRole;

const POLL_INTERVAL_SECS: u64 = 15;
const MAX_ACCUMULATED_GAME_EVENTS: usize = 2_000;
/// 3 days of opponent inactivity enables claiming abandonment victory.
const ABANDONMENT_CLAIM_SECS: u64 = crate::stores::chess::state_reconstructor::ABANDONMENT_CLAIM_SECS;

fn resolve_display_name(pubkey: &PublicKey) -> String {
    let pk_hex = pubkey.to_hex();
    if let Some(profile) = crate::stores::profiles::get_cached_profile_tracked(&pk_hex) {
        return profile.get_display_name();
    }
    crate::utils::format::truncate_pubkey(&pk_hex)
}

#[allow(clippy::too_many_arguments)]
fn merge_and_reconstruct(
    incoming: &[nostr::event::Event],
    expected_game_id: Option<EventId>,
    my_pubkey: Option<PublicKey>,
    mut game_events: Signal<Vec<nostr::event::Event>>,
    mut game_state: Signal<GameState>,
    mut viewer_role: Signal<ViewerRole>,
    mut start_event_id: Signal<Option<EventId>>,
    mut head_event_id: Signal<Option<EventId>>,
    mut last_move_at: Signal<u64>,
    mut opponent_pubkey: Signal<Option<PublicKey>>,
    mut draw_offered_by_opponent: Signal<bool>,
    mut desync_warning: Signal<Option<String>>,
    mut game_title: Signal<String>,
) -> bool {
    {
        let mut stored = game_events.write();
        for ev in incoming {
            if !stored.iter().any(|existing| existing.id == ev.id) {
                stored.push(ev.clone());
            }
        }
        if stored.len() > MAX_ACCUMULATED_GAME_EVENTS {
            let start_ev = expected_game_id
                .and_then(|eid| stored.iter().find(|e| e.id == eid).cloned());
            stored.sort_compact_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
            let excess = stored.len() - MAX_ACCUMULATED_GAME_EVENTS;
            stored.drain(..excess);
            if let Some(se) = start_ev
                && !stored.iter().any(|e| e.id == se.id)
            {
                stored.insert(0, se);
            }
        }
    }

    let snapshot_events = game_events.peek().clone();
    let Ok(reconstructed) = crate::stores::chess::state_reconstructor::reconstruct_for_game(
        &snapshot_events,
        expected_game_id.as_ref(),
        my_pubkey.as_ref(),
    ) else {
        return false;
    };

    // Preserve any newer optimistic local move not yet echoed back from relays,
    // unless the game is now over or remote chain caught up/overtook us.
    let current_len = game_state.peek().san_list().len();
    let remote_len = reconstructed.move_history.len();
    if remote_len >= current_len || reconstructed.is_game_over {
        let actual_fen = reconstructed.game_state.fen();
        if let Some(ref reported_fen) = reconstructed.reported_head_fen {
            if !GameState::fen_matches_lenient(&actual_fen, reported_fen) {
                desync_warning.set(Some("Board state mismatch with relay data".to_string()));
            } else {
                desync_warning.set(None);
            }
        } else {
            desync_warning.set(None);
        }
        game_state.set(reconstructed.game_state);
        head_event_id.set(Some(reconstructed.head_event_id));
        last_move_at.set(reconstructed.last_move_at);
    }

    viewer_role.set(reconstructed.viewer_role);
    start_event_id.set(Some(reconstructed.start_event_id));

    if let Some(my_pk) = my_pubkey {
        let opponent = if reconstructed.white_pubkey == my_pk {
            reconstructed.black_pubkey
        } else if reconstructed.black_pubkey == Some(my_pk) {
            Some(reconstructed.white_pubkey)
        } else {
            None
        };
        opponent_pubkey.set(opponent);
        draw_offered_by_opponent.set(
            reconstructed
                .draw_offered_by
                .is_some_and(|offerer| offerer != my_pk),
        );
    } else {
        opponent_pubkey.set(None);
        draw_offered_by_opponent.set(false);
    }

    let w = resolve_display_name(&reconstructed.white_pubkey);
    let b = reconstructed
        .black_pubkey
        .as_ref()
        .map(resolve_display_name)
        .unwrap_or_else(|| "Waiting...".to_string());
    let status = if reconstructed.is_game_over {
        let r = reconstructed.result.unwrap_or_default();
        format!("{} vs {} — Game Over: {}", w, b, r)
    } else {
        format!("{} vs {}", w, b)
    };
    game_title.set(status);
    true
}

#[component]
pub fn ChessGameDetail(game_id: String) -> Element {
    let open = use_signal(|| true);
    let game_state: Signal<GameState> = use_signal(GameState::new_game);
    let viewer_role = use_signal(|| ViewerRole::Spectator);
    let is_loading = use_signal(|| true);
    let game_title = use_signal(String::new);
    let start_event_id: Signal<Option<EventId>> = use_signal(|| None);
    let head_event_id: Signal<Option<EventId>> = use_signal(|| None);
    let last_move_at: Signal<u64> = use_signal(|| 0);
    let opponent_pubkey: Signal<Option<PublicKey>> = use_signal(|| None);
    let publish_error: Signal<Option<String>> = use_signal(|| None);
    let desync_warning: Signal<Option<String>> = use_signal(|| None);
    let mut show_resign_confirm = use_signal(|| false);
    let mut draw_offered_by_opponent: Signal<bool> = use_signal(|| false);
    let mut game_events: Signal<Vec<nostr::event::Event>> = use_signal(Vec::new);

    let mut poll_task: Signal<Option<Task>> = use_signal(|| None);
    let guard = use_stale_guard();

    let resolved_id = crate::utils::nips::chess::parse_game_id(&game_id)
        .and_then(|hex| EventId::from_hex(&hex).ok());
    let event_id = resolved_id;

    let my_pubkey = crate::stores::auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .and_then(|pk| PublicKey::from_hex(&pk).ok());

    let move_count = game_state.read().san_list().len();
    let is_game_over = game_state.read().is_game_over()
        || game_title.read().contains("Game Over");
    let is_interactive = !matches!(*viewer_role.read(), ViewerRole::Spectator) && !is_game_over;
    let is_my_turn = match *viewer_role.read() {
        ViewerRole::WhitePlayer => move_count.is_multiple_of(2),
        ViewerRole::BlackPlayer => !move_count.is_multiple_of(2),
        ViewerRole::Spectator => false,
    };
    let last_ts = *last_move_at.read();
    let can_claim_abandonment = is_interactive
        && !is_my_turn
        && move_count > 0
        && last_ts > 0
        && crate::platform::timestamp::now_secs().saturating_sub(last_ts) >= ABANDONMENT_CLAIM_SECS;

    let move_since = use_pinned_since(event_id);
    let sub_filter = event_id.map(|eid| {
        crate::stores::chess::filter_builder::game_moves_subscription_filter_since(
            &eid,
            move_since,
        )
    });

    use_relay_subscription_to(sub_filter, None, chess_relay_urls(), move |event| {
        if JesterContent::parse(&event.content).is_none() {
            return;
        }
        merge_and_reconstruct(
            std::slice::from_ref(event),
            event_id,
            my_pubkey,
            game_events,
            game_state,
            viewer_role,
            start_event_id,
            head_event_id,
            last_move_at,
            opponent_pubkey,
            draw_offered_by_opponent,
            desync_warning,
            game_title,
        );
    });

    use_effect(move || {
        let mut is_loading = is_loading;
        let mut game_title = game_title;
        let event_id = event_id;
        let my_pubkey = my_pubkey;

        if let Some(t) = poll_task.write().take() {
            t.cancel();
        }

        let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }

        let stamp = guard.bump();
        let task = spawn(async move {
            let Some(eid) = event_id else {
                is_loading.set(false);
                return;
            };

            let filters = crate::stores::chess::filter_builder::game_events_filter(&eid);
            let mut all_events = vec![];
            for f in filters {
                let fallback_filter = f.clone();
                match crate::stores::nostr_client::fetching::fetch_chess_events(
                    f,
                    std::time::Duration::from_secs(10),
                )
                .await
                {
                    Ok(events) => all_events.extend(events),
                    Err(e) => {
                        log::warn!("Chess relay fetch failed, trying connected relays: {}", e);
                        if let Ok(fallback) = crate::stores::nostr_client::fetching::fetch_events_from_connected_relays(
                            fallback_filter,
                            std::time::Duration::from_secs(10),
                        )
                        .await
                        {
                            all_events.extend(fallback);
                        }
                    }
                }
            }

            if guard.is_stale(stamp) {
                return;
            }

            let reconstructed_ok = merge_and_reconstruct(
                &all_events,
                Some(eid),
                my_pubkey,
                game_events,
                game_state,
                viewer_role,
                start_event_id,
                head_event_id,
                last_move_at,
                opponent_pubkey,
                draw_offered_by_opponent,
                desync_warning,
                game_title,
            );
            if !reconstructed_ok {
                game_title.set("Failed to reconstruct game".to_string());
            }
            is_loading.set(false);

            loop {
                crate::platform::timer::sleep(std::time::Duration::from_secs(POLL_INTERVAL_SECS))
                    .await;
                if guard.is_stale(stamp) {
                    return;
                }
                let poll_filters = crate::stores::chess::filter_builder::game_events_filter(&eid);
                let mut poll_events = vec![];
                for f in poll_filters {
                    if let Ok(events) = crate::stores::nostr_client::fetching::fetch_chess_events(
                        f,
                        std::time::Duration::from_secs(5),
                    )
                    .await
                    {
                        poll_events.extend(events);
                    }
                }
                if !poll_events.is_empty() && !guard.is_stale(stamp) {
                    merge_and_reconstruct(
                        &poll_events,
                        Some(eid),
                        my_pubkey,
                        game_events,
                        game_state,
                        viewer_role,
                        start_event_id,
                        head_event_id,
                        last_move_at,
                        opponent_pubkey,
                        draw_offered_by_opponent,
                        desync_warning,
                        game_title,
                    );
                }
            }
        });
        poll_task.set(Some(task));
    });

    let perspective = match *viewer_role.read() {
        ViewerRole::BlackPlayer => rschess::Color::Black,
        _ => rschess::Color::White,
    };

    let white_pubkey = {
        let role = *viewer_role.read();
        let opp = *opponent_pubkey.read();
        match role {
            ViewerRole::WhitePlayer => my_pubkey,
            ViewerRole::BlackPlayer => opp,
            ViewerRole::Spectator => None,
        }
    };
    let black_pubkey = {
        let role = *viewer_role.read();
        let opp = *opponent_pubkey.read();
        match role {
            ViewerRole::BlackPlayer => my_pubkey,
            ViewerRole::WhitePlayer => opp,
            ViewerRole::Spectator => None,
        }
    };

    let white_name = white_pubkey
        .as_ref()
        .map(resolve_display_name)
        .unwrap_or_else(|| "White".to_string());
    let black_name = black_pubkey
        .as_ref()
        .map(resolve_display_name)
        .unwrap_or_else(|| "Black".to_string());

    let on_move_cb = use_callback(move |san: String| {
        let mut game_state = game_state;
        let mut head_event_id = head_event_id;
        let mut last_move_at = last_move_at;
        let mut publish_error = publish_error;
        let mut game_title = game_title;
        let mut draw_offered_by_opponent = draw_offered_by_opponent;

        let role = *viewer_role.peek();
        let current_moves = game_state.peek().san_list().len();
        let turn_matches = match role {
            ViewerRole::WhitePlayer => current_moves.is_multiple_of(2),
            ViewerRole::BlackPlayer => !current_moves.is_multiple_of(2),
            ViewerRole::Spectator => false,
        };
        if !turn_matches
            || game_state.peek().is_game_over()
            || game_title.peek().contains("Game Over")
        {
            return;
        }

        let start = *start_event_id.peek();
        let head = *head_event_id.peek();
        let opponent = *opponent_pubkey.peek();
        let (Some(start_eid), Some(head_eid), Some(opp_pk)) = (start, head, opponent) else {
            publish_error.set(Some("Cannot publish move: missing game context".to_string()));
            return;
        };

        // Capture clean pre-move snapshot and pre-move history BEFORE applying `san`,
        // because `JesterContent::new_move` appends `san` onto the provided history.
        let (snapshot, pre_move_history) = {
            let gs = game_state.peek();
            (gs.snapshot(), gs.san_list().to_vec())
        };

        let (fen, is_over, is_checkmate, is_stalemate, game_result) = {
            let mut gs = game_state.write();
            if let Err(e) = gs.make_move_san(&san) {
                log::warn!("Rejected invalid local move '{}': {}", san, e);
                return;
            }
            (
                gs.fen(),
                gs.is_game_over(),
                gs.is_checkmate(),
                gs.is_stalemate(),
                gs.game_result(),
            )
        };

        // Making a move declines any pending opponent draw offer (accepting a draw
        // requires clicking the explicit "Accept" button).
        draw_offered_by_opponent.set(false);

        let mut content = JesterContent::new_move(&fen, &san, &pre_move_history);
        if is_over {
            let result_str = match game_result {
                Some(r) => format!("{}", r),
                None => "*".to_string(),
            };
            let termination = if is_checkmate {
                "checkmate"
            } else if is_stalemate {
                "stalemate"
            } else {
                "normal"
            };
            content.result = Some(result_str);
            content.termination = Some(termination.to_string());
        }

        spawn(async move {
            match crate::stores::chess::publish::publish_move(
                &start_eid,
                &head_eid,
                &opp_pk,
                content,
            )
            .await
            {
                Ok(new_event_id) => {
                    head_event_id.set(Some(new_event_id));
                    last_move_at.set(crate::platform::timestamp::now_secs());
                    publish_error.set(None);
                }
                Err(e) => {
                    log::warn!("Failed to publish move: {}", e);
                    game_state.write().restore_snapshot(snapshot);
                    publish_error.set(Some(format!("Failed to publish move: {}", e)));
                    return;
                }
            }

            if is_over {
                let result_str = match game_result {
                    Some(r) => format!("{}", r),
                    None => "*".to_string(),
                };

                let mut title = game_title.read().clone();
                if !title.contains("Game Over") {
                    title = format!("{} — Game Over: {}", title, result_str);
                    game_title.set(title);
                }

                let white_pk = match role {
                    ViewerRole::WhitePlayer => crate::stores::auth_store::AUTH_STATE
                        .read()
                        .pubkey
                        .clone()
                        .and_then(|pk| PublicKey::from_hex(&pk).ok())
                        .unwrap_or_else(|| {
                            PublicKey::from_hex(
                                "0000000000000000000000000000000000000000000000000000000000000001",
                            )
                            .unwrap()
                        }),
                    ViewerRole::BlackPlayer => opp_pk,
                    ViewerRole::Spectator => return,
                };
                let black_pk = match role {
                    ViewerRole::BlackPlayer => crate::stores::auth_store::AUTH_STATE
                        .read()
                        .pubkey
                        .clone()
                        .and_then(|pk| PublicKey::from_hex(&pk).ok())
                        .unwrap_or_else(|| {
                            PublicKey::from_hex(
                                "0000000000000000000000000000000000000000000000000000000000000001",
                            )
                            .unwrap()
                        }),
                    ViewerRole::WhitePlayer => opp_pk,
                    ViewerRole::Spectator => return,
                };

                let white_name = resolve_display_name(&white_pk);
                let black_name = resolve_display_name(&black_pk);
                let alt = format!("Chess: {} vs {} — {}", white_name, black_name, result_str);

                let tags = vec![
                    ("White".to_string(), white_name),
                    ("Black".to_string(), black_name),
                ];

                let pgn_res = game_state.read().to_pgn(tags);
                if let Ok(pgn_text) = pgn_res {
                    let _ = crate::stores::chess::publish::publish_pgn_game(
                        pgn_text,
                        Some(opp_pk),
                        alt,
                        Some(start_eid),
                    )
                    .await;
                }
            }
        });
    });

    let on_move_handler: Option<EventHandler<String>> = if is_interactive && is_my_turn {
        Some(on_move_cb)
    } else {
        None
    };

    let on_draw_offer = {
        let mut publish_error = publish_error;
        move |_| {
            let start = *start_event_id.read();
            let head = *head_event_id.read();
            let opponent = *opponent_pubkey.read();
            let (Some(start_eid), Some(head_eid), Some(opp_pk)) = (start, head, opponent) else {
                publish_error.set(Some("Cannot offer draw: missing game context".to_string()));
                return;
            };
            let gs = game_state.read();
            let fen = gs.fen();
            let history = gs.san_list().to_vec();
            drop(gs);

            // Standalone draw offer at the current ply (do NOT duplicate the last SAN onto history).
            let mut content = JesterContent::new_terminal(&fen, &history, "", "");
            content.result = None;
            content.termination = None;
            content.draw_offered = Some(true);

            spawn(async move {
                if let Err(e) = crate::stores::chess::publish::publish_move(
                    &start_eid,
                    &head_eid,
                    &opp_pk,
                    content,
                )
                .await
                {
                    publish_error.set(Some(format!("Failed to offer draw: {}", e)));
                }
            });
        }
    };

    let on_claim_abandonment = {
        let mut game_title = game_title;
        let mut publish_error = publish_error;
        move |_| {
            let start = *start_event_id.read();
            let head = *head_event_id.read();
            let opponent = *opponent_pubkey.read();
            let role = *viewer_role.read();
            let (Some(start_eid), Some(head_eid), Some(opp_pk)) = (start, head, opponent) else {
                publish_error.set(Some(
                    "Cannot claim abandonment: missing game context".to_string(),
                ));
                return;
            };
            let win_result = match role {
                ViewerRole::WhitePlayer => "1-0",
                ViewerRole::BlackPlayer => "0-1",
                ViewerRole::Spectator => return,
            };
            let gs = game_state.read();
            let fen = gs.fen();
            let history = gs.san_list().to_vec();
            drop(gs);

            let content = JesterContent::new_terminal(&fen, &history, win_result, "abandonment");
            spawn(async move {
                match crate::stores::chess::publish::publish_game_end(
                    &start_eid,
                    &head_eid,
                    &opp_pk,
                    content,
                )
                .await
                {
                    Ok(_) => {
                        let mut title = game_title.read().clone();
                        if !title.contains("Game Over") {
                            title = format!("{} — Game Over: {}", title, win_result);
                            game_title.set(title);
                        }
                    }
                    Err(e) => {
                        publish_error.set(Some(format!("Failed to claim victory: {}", e)));
                    }
                }
            });
        }
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24 lg:pb-12",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-30 bg-background/85 backdrop-blur-md border-b border-border/60 pt-safe-top lg:pt-0",
                div { class: "max-w-2xl mx-auto h-[52px] px-3 sm:px-4 flex items-center gap-2.5",
                    Link {
                        to: Route::ChessHome {},
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        title: "Back to Chess Lobby",
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    }
                    CrownIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                    h1 { class: "text-sm sm:text-base font-bold text-foreground truncate flex-1",
                        {game_title.read().clone()}
                    }
                }
            }

            div { class: "max-w-2xl mx-auto px-4 py-4 space-y-4",
                if *is_loading.read() {
                    div { class: "flex justify-center py-16",
                        SpinnerIcon { class: "w-8 h-8 animate-spin text-primary".to_string() }
                    }
                } else {
                    // Black player info (top)
                    div { class: "flex items-center gap-2 px-1",
                        div { class: "w-4 h-4 rounded-full bg-zinc-800 border border-border" }
                        span { class: "text-sm font-medium text-foreground", {black_name.clone()} }
                    }

                    // Board
                    ChessBoard {
                        game_state: game_state,
                        interactive: is_interactive && is_my_turn,
                        viewer_role: *viewer_role.read(),
                        perspective: perspective,
                        on_move: on_move_handler,
                    }

                    // White player info (bottom)
                    div { class: "flex items-center gap-2 px-1",
                        div { class: "w-4 h-4 rounded-full bg-white border border-border" }
                        span { class: "text-sm font-medium text-foreground", {white_name.clone()} }
                    }

                    // Move history
                    div { class: "mt-4 rounded-2xl border border-border bg-card p-3.5",
                        h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground mb-2", "Moves" }
                        div { class: "text-sm text-foreground/90 font-mono leading-relaxed",
                            {
                                let movetext = game_state.read().movetext();
                                if movetext.is_empty() {
                                    "No moves yet".to_string()
                                } else {
                                    movetext
                                }
                            }
                        }
                    }

                    // Desync warning
                    if let Some(warning) = desync_warning.read().as_ref() {
                        div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 space-y-2",
                            p { class: "text-sm text-amber-600 dark:text-amber-400", {warning.clone()} }
                            {
                                let game_id_for_resync = game_id.clone();
                                let my_pubkey_for_resync = my_pubkey;
                                rsx! {
                                    button {
                                        class: "px-3 py-1.5 rounded-lg border border-amber-500/30 text-amber-600 dark:text-amber-400 text-xs hover:bg-amber-500/10 transition cursor-pointer",
                                        onclick: move |_| {
                                            let eid = crate::utils::nips::chess::parse_game_id(&game_id_for_resync)
                                                .and_then(|hex| EventId::from_hex(&hex).ok());
                                            let my_pk = my_pubkey_for_resync;
                                            spawn(async move {
                                                let Some(event_id) = eid else { return };
                                                let resync_filters = crate::stores::chess::filter_builder::game_events_filter(&event_id);
                                                let mut resync_events = vec![];
                                                for f in resync_filters {
                                                    if let Ok(events) = crate::stores::nostr_client::fetching::fetch_chess_events(
                                                        f,
                                                        std::time::Duration::from_secs(10),
                                                    ).await {
                                                        resync_events.extend(events);
                                                    }
                                                }
                                                game_events.write().clear();
                                                merge_and_reconstruct(
                                                    &resync_events,
                                                    Some(event_id),
                                                    my_pk,
                                                    game_events,
                                                    game_state,
                                                    viewer_role,
                                                    start_event_id,
                                                    head_event_id,
                                                    last_move_at,
                                                    opponent_pubkey,
                                                    draw_offered_by_opponent,
                                                    desync_warning,
                                                    game_title,
                                                );
                                            });
                                        },
                                        "Re-sync from relay"
                                    }
                                }
                            }
                        }
                    }

                    // Draw offer from opponent
                    if *draw_offered_by_opponent.read() && is_interactive {
                        div { class: "rounded-xl border border-primary/30 bg-primary/10 p-3.5 space-y-2",
                            p { class: "text-sm font-medium text-primary", "Opponent offers a draw" }
                            div { class: "flex gap-2",
                                button {
                                    class: "flex-1 px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                                    onclick: {
                                        let mut draw_offered_by_opponent = draw_offered_by_opponent;
                                        let mut game_title = game_title;
                                        let mut publish_error = publish_error;
                                        move |_| {
                                            draw_offered_by_opponent.set(false);
                                            let start = *start_event_id.read();
                                            let head = *head_event_id.read();
                                            let opponent = *opponent_pubkey.read();
                                            let (Some(start_eid), Some(head_eid), Some(opp_pk)) = (start, head, opponent) else {
                                                return;
                                            };
                                            let gs = game_state.read();
                                            let fen = gs.fen();
                                            let history = gs.san_list().to_vec();
                                            drop(gs);

                                            let content = JesterContent::new_terminal(
                                                &fen,
                                                &history,
                                                "1/2-1/2",
                                                "draw_agreement",
                                            );

                                            let mut title = game_title.read().clone();
                                            if !title.contains("Game Over") {
                                                title = format!("{} — Game Over: 1/2-1/2", title);
                                                game_title.set(title);
                                            }

                                            spawn(async move {
                                                if let Err(e) = crate::stores::chess::publish::publish_game_end(
                                                    &start_eid,
                                                    &head_eid,
                                                    &opp_pk,
                                                    content,
                                                )
                                                .await
                                                {
                                                    publish_error.set(Some(format!("Failed to accept draw: {}", e)));
                                                }
                                            });
                                        }
                                    },
                                    "Accept"
                                }
                                button {
                                    class: "flex-1 px-4 py-2 border border-border rounded-xl text-sm hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        draw_offered_by_opponent.set(false);
                                    },
                                    "Decline"
                                }
                            }
                        }
                    }

                    // Publish error
                    if let Some(err) = publish_error.read().as_ref() {
                        div { class: "rounded-xl border border-destructive/30 bg-destructive/10 p-3",
                            p { class: "text-sm text-destructive", {err.clone()} }
                        }
                    }

                    // Actions
                    div { class: "flex flex-wrap gap-2 mt-4",
                        if is_interactive {
                            button {
                                class: "px-4 py-2 border border-primary/30 text-primary rounded-xl text-sm font-medium hover:bg-primary/10 transition cursor-pointer",
                                onclick: on_draw_offer,
                                "Offer Draw"
                            }
                            if can_claim_abandonment {
                                button {
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 bg-amber-500 text-white rounded-xl text-sm font-semibold hover:bg-amber-600 transition cursor-pointer",
                                    onclick: on_claim_abandonment,
                                    AwardIcon { class: "w-4 h-4".to_string() }
                                    "Claim Victory (3-day Abandonment)"
                                }
                            }
                            button {
                                class: "px-4 py-2 border border-destructive/30 text-destructive rounded-xl text-sm font-medium hover:bg-destructive/10 transition cursor-pointer",
                                disabled: *show_resign_confirm.read(),
                                onclick: move |_| {
                                    show_resign_confirm.set(true);
                                },
                                "Resign"
                            }
                        }
                    }

                    // Resign confirmation
                    if *show_resign_confirm.read() {
                        Modal {
                            open: open,
                            size: ModalSize::Sm,
                            class: "rounded-xl p-6 mx-4 space-y-4".to_string(),
                            dismissible: false,
                            DialogTitle { class: "text-lg font-semibold text-foreground", "Confirm Resign" }
                            p { class: "text-sm text-muted-foreground",
                                "Are you sure you want to resign? This cannot be undone."
                            }
                            div { class: "flex gap-3",
                                button {
                                    class: "flex-1 px-4 py-2 border border-border rounded-xl text-sm hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        show_resign_confirm.set(false);
                                    },
                                    "Cancel"
                                }
                                button {
                                    class: "flex-1 px-4 py-2 bg-destructive text-destructive-foreground rounded-xl text-sm font-semibold hover:bg-destructive/90 transition cursor-pointer",
                                    onclick: {
                                        let mut show_resign_confirm = show_resign_confirm;
                                        let mut game_title = game_title;
                                        let mut publish_error = publish_error;
                                        move |_| {
                                            show_resign_confirm.set(false);
                                            let start = *start_event_id.read();
                                            let head = *head_event_id.read();
                                            let opponent = *opponent_pubkey.read();
                                            let role = *viewer_role.read();

                                            let (Some(start_eid), Some(head_eid), Some(opp_pk)) = (start, head, opponent) else {
                                                publish_error.set(Some("Cannot resign: missing game context".to_string()));
                                                return;
                                            };

                                            let result = match role {
                                                ViewerRole::WhitePlayer => "0-1",
                                                ViewerRole::BlackPlayer => "1-0",
                                                ViewerRole::Spectator => return,
                                            };

                                            let gs = game_state.read();
                                            let fen = gs.fen();
                                            let history = gs.san_list().to_vec();
                                            drop(gs);

                                            let end_content = JesterContent::new_terminal(
                                                &fen,
                                                &history,
                                                result,
                                                "resignation",
                                            );

                                            spawn(async move {
                                                match crate::stores::chess::publish::publish_game_end(
                                                    &start_eid,
                                                    &head_eid,
                                                    &opp_pk,
                                                    end_content,
                                                )
                                                .await
                                                {
                                                    Ok(_) => {
                                                        let mut title = game_title.read().clone();
                                                        if !title.contains("Game Over") {
                                                            title = format!("{} — Game Over: {}", title, result);
                                                            game_title.set(title);
                                                        }
                                                    }
                                                    Err(e) => {
                                                        publish_error.set(Some(format!("Failed to resign: {}", e)));
                                                    }
                                                }
                                            });
                                        }
                                    },
                                    "Resign"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
