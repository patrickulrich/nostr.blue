//! `/games/chess/:game_id` — Live Jester Nostr Chess Match View.
//!
//! Modernized with unified `52px` frosted sticky header, targeted
//! `use_relay_subscription_to` on `chess_relay_urls()`, `use_stale_guard()`,
//! semantic status styling, and 3-day Abandonment Victory claim.

use std::collections::HashMap;

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use dioxus::core::Task;
use nostr_sdk::prelude::{EventId, PublicKey};

use crate::components::chess::ChessBoard;
use crate::components::icons::{ArrowLeftIcon, AwardIcon, CrownIcon, SpinnerIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, UserAvatar};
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

fn resolve_avatar_picture(pubkey: &PublicKey) -> Option<String> {
    let pk_hex = pubkey.to_hex();
    crate::stores::profiles::get_cached_profile_tracked(&pk_hex).and_then(|p| p.picture)
}

fn active_chess_pubkey_peek() -> Option<PublicKey> {
    crate::stores::auth_store::AUTH_STATE
        .peek()
        .pubkey
        .as_deref()
        .and_then(|pk| PublicKey::from_hex(pk).ok())
}

/// Evict excess accumulated game events under spam pressure WITHOUT ever
/// dropping the start event, any move in the verified move chain, or player
/// control/terminal events.
fn prune_accumulated_game_events(
    stored: &mut Vec<nostr::event::Event>,
    expected_game_id: Option<EventId>,
    my_pubkey: Option<PublicKey>,
    max_events: usize,
) {
    if stored.len() <= max_events {
        return;
    }
    let protected_ids = crate::stores::chess::state_reconstructor::protected_game_event_ids(
        stored,
        expected_game_id.as_ref(),
        my_pubkey.as_ref(),
    );
    let mut protected = Vec::new();
    let mut unverified = Vec::new();
    for ev in stored.drain(..) {
        if protected_ids.contains(&ev.id) {
            protected.push(ev);
        } else {
            unverified.push(ev);
        }
    }
    let remaining_budget = max_events.saturating_sub(protected.len());
    if unverified.len() > remaining_budget {
        unverified.sort_compact_by(|a, b| {
            a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))
        });
        let drop_count = unverified.len() - remaining_budget;
        unverified.drain(..drop_count);
    }
    stored.extend(protected);
    stored.extend(unverified);
}

#[allow(clippy::too_many_arguments)]
fn merge_and_reconstruct(
    incoming: &[nostr::event::Event],
    expected_game_id: Option<EventId>,
    my_pubkey: Option<PublicKey>,
    record_live_observed: bool,
    mut game_events: Signal<Vec<nostr::event::Event>>,
    mut observed_timestamps: Signal<HashMap<EventId, u64>>,
    mut game_state: Signal<GameState>,
    mut terminal_game_over: Signal<bool>,
    mut viewer_role: Signal<ViewerRole>,
    mut start_event_id: Signal<Option<EventId>>,
    mut head_event_id: Signal<Option<EventId>>,
    mut last_move_at: Signal<u64>,
    mut abandonment_anchor_at: Signal<u64>,
    mut opponent_has_participated: Signal<bool>,
    mut white_player_pubkey: Signal<Option<PublicKey>>,
    mut black_player_pubkey: Signal<Option<PublicKey>>,
    mut opponent_pubkey: Signal<Option<PublicKey>>,
    mut draw_offered_by_opponent: Signal<bool>,
    mut desync_warning: Signal<Option<String>>,
    mut game_title: Signal<String>,
) -> bool {
    let now = crate::platform::timestamp::now_secs();
    {
        let mut stored = game_events.write();
        for ev in incoming {
            if !stored.iter().any(|existing| existing.id == ev.id) {
                if record_live_observed {
                    observed_timestamps.write().entry(ev.id).or_insert(now);
                }
                stored.push(ev.clone());
            }
        }
        prune_accumulated_game_events(
            &mut stored,
            expected_game_id,
            my_pubkey,
            MAX_ACCUMULATED_GAME_EVENTS,
        );
    }

    let snapshot_events = game_events.peek().clone();
    let observed_snapshot = observed_timestamps.peek().clone();
    let Ok(reconstructed) = crate::stores::chess::state_reconstructor::reconstruct_for_game_at(
        &snapshot_events,
        expected_game_id.as_ref(),
        my_pubkey.as_ref(),
        Some(now),
        Some(&observed_snapshot),
    ) else {
        return false;
    };

    // Preserve any newer optimistic local move not yet echoed back from relays,
    // unless the game is now over or remote chain caught up/overtook us.
    // Also preserve the user's history-review cursor across periodic polls.
    let (current_len, prev_pointer, was_viewing_history) = {
        let cur = game_state.peek();
        (cur.san_list().len(), cur.pointer(), cur.is_viewing_history())
    };
    let remote_len = reconstructed.move_history.len();
    if remote_len >= current_len || reconstructed.is_game_over {
        let mut next_gs = reconstructed.game_state;
        let actual_fen = next_gs.head_fen();
        if let Some(ref reported_fen) = reconstructed.reported_head_fen {
            if !GameState::fen_matches_lenient(&actual_fen, reported_fen) {
                desync_warning.set(Some("Board state mismatch with relay data".to_string()));
            } else {
                desync_warning.set(None);
            }
        } else {
            desync_warning.set(None);
        }
        if was_viewing_history {
            next_gs.set_pointer(prev_pointer);
        }
        game_state.set(next_gs);
        terminal_game_over.set(reconstructed.is_game_over);
        head_event_id.set(Some(reconstructed.head_event_id));
        last_move_at.set(reconstructed.last_move_at);
        abandonment_anchor_at.set(reconstructed.abandonment_anchor_at);
        opponent_has_participated.set(reconstructed.opponent_has_participated);
    }

    viewer_role.set(reconstructed.viewer_role);
    start_event_id.set(Some(reconstructed.start_event_id));
    white_player_pubkey.set(reconstructed.white_pubkey);
    black_player_pubkey.set(reconstructed.black_pubkey);

    if let Some(my_pk) = my_pubkey {
        let opponent = match reconstructed.viewer_role {
            ViewerRole::WhitePlayer => reconstructed.black_pubkey,
            ViewerRole::BlackPlayer => reconstructed.white_pubkey,
            ViewerRole::Spectator => None,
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

    let w = reconstructed
        .white_pubkey
        .as_ref()
        .map(resolve_display_name)
        .unwrap_or_else(|| "Waiting...".to_string());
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
fn ChessPlayerBar(pubkey: Option<PublicKey>, is_white: bool, is_turn: bool) -> Element {
    let display_name = pubkey
        .as_ref()
        .map(resolve_display_name)
        .unwrap_or_else(|| "Waiting for opponent...".to_string());
    let avatar_pic = pubkey.as_ref().and_then(resolve_avatar_picture);
    let pk_hex = pubkey.as_ref().map(|pk| pk.to_hex());
    let color_label = if is_white { "White" } else { "Black" };

    rsx! {
        div { class: "flex items-center justify-between gap-2 px-1 py-1",
            div { class: "flex items-center gap-2.5 min-w-0",
                if let Some(hex) = pk_hex {
                    UserAvatar {
                        picture: avatar_pic,
                        name: display_name.clone(),
                        author_pubkey: Some(hex),
                        class: "w-7 h-7 rounded-full shrink-0".to_string(),
                    }
                } else {
                    div { class: "w-7 h-7 rounded-full bg-muted border border-border flex items-center justify-center text-xs text-muted-foreground shrink-0",
                        "?"
                    }
                }
                div {
                    class: if is_white {
                        "w-3 h-3 rounded-full bg-white border border-border shrink-0"
                    } else {
                        "w-3 h-3 rounded-full bg-zinc-800 border border-border shrink-0"
                    },
                    title: "{color_label}",
                }
                span { class: "text-sm font-medium text-foreground truncate", "{display_name}" }
                span { class: "text-xs text-muted-foreground shrink-0", "({color_label})" }
            }
            if is_turn {
                span { class: "px-2 py-0.5 text-[11px] font-semibold rounded-full bg-primary/12 text-primary shrink-0",
                    "To move"
                }
            }
        }
    }
}

#[component]
pub fn ChessGameDetail(game_id: String) -> Element {
    let open = use_signal(|| true);
    let mut game_state: Signal<GameState> = use_signal(GameState::new_game);
    let mut terminal_game_over: Signal<bool> = use_signal(|| false);
    let mut viewer_role = use_signal(|| ViewerRole::Spectator);
    let mut is_loading = use_signal(|| true);
    let mut game_title = use_signal(String::new);
    let mut start_event_id: Signal<Option<EventId>> = use_signal(|| None);
    let mut head_event_id: Signal<Option<EventId>> = use_signal(|| None);
    let mut last_move_at: Signal<u64> = use_signal(|| 0);
    let mut abandonment_anchor_at: Signal<u64> = use_signal(|| 0);
    let mut opponent_has_participated: Signal<bool> = use_signal(|| false);
    let mut white_player_pubkey: Signal<Option<PublicKey>> = use_signal(|| None);
    let mut black_player_pubkey: Signal<Option<PublicKey>> = use_signal(|| None);
    let mut opponent_pubkey: Signal<Option<PublicKey>> = use_signal(|| None);
    let mut publish_error: Signal<Option<String>> = use_signal(|| None);
    let mut desync_warning: Signal<Option<String>> = use_signal(|| None);
    let mut show_resign_confirm = use_signal(|| false);
    let mut draw_offered_by_opponent: Signal<bool> = use_signal(|| false);
    let mut game_events: Signal<Vec<nostr::event::Event>> = use_signal(Vec::new);
    let mut observed_timestamps: Signal<HashMap<EventId, u64>> = use_signal(HashMap::new);
    let mut last_loaded_event_id: Signal<Option<EventId>> = use_signal(|| None);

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
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();

    let (move_count, side_to_move, head_game_over) = {
        let gs_r = game_state.read();
        (
            gs_r.san_list().len(),
            gs_r.head_side_to_move(),
            gs_r.head_is_game_over(),
        )
    };
    let is_game_over = head_game_over || *terminal_game_over.read();
    let is_interactive = !matches!(*viewer_role.read(), ViewerRole::Spectator) && !is_game_over;
    let both_seats_bound =
        white_player_pubkey.read().is_some() && black_player_pubkey.read().is_some();
    let is_my_turn = match *viewer_role.read() {
        ViewerRole::WhitePlayer => move_count.is_multiple_of(2),
        ViewerRole::BlackPlayer => !move_count.is_multiple_of(2),
        ViewerRole::Spectator => false,
    };
    let anchor_ts = *abandonment_anchor_at.read();
    let can_claim_abandonment = is_interactive
        && both_seats_bound
        && !is_my_turn
        && move_count > 0
        && *opponent_has_participated.read()
        && anchor_ts > 0
        && crate::platform::timestamp::now_secs().saturating_sub(anchor_ts) >= ABANDONMENT_CLAIM_SECS;

    // Prefetch Nostr profiles for both players so players AND spectators always see
    // real display names and avatars.
    use_effect(move || {
        let w = *white_player_pubkey.read();
        let b = *black_player_pubkey.read();
        if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        for pk in [w, b].into_iter().flatten() {
            let pk_hex = pk.to_hex();
            if crate::stores::profiles::get_cached_profile(&pk_hex).is_none() {
                spawn(async move {
                    let _ = crate::stores::profiles::fetch_profile(pk_hex).await;
                });
            }
        }
    });

    let move_since = use_pinned_since(event_id);
    let sub_filter = event_id.map(|eid| {
        crate::stores::chess::filter_builder::game_moves_subscription_filter_since(
            &eid,
            move_since,
        )
    });

    use_relay_subscription_to(sub_filter, None, chess_relay_urls(), move |event| {
        let Some(eid) = event_id else {
            return;
        };
        if *last_loaded_event_id.peek() != Some(eid) {
            return;
        }
        let eid_hex = eid.to_hex();
        let belongs_to_game = event.id == eid
            || event
                .tags
                .iter()
                .any(|t| t.kind() == "e" && t.content().is_some_and(|c| c.eq_ignore_ascii_case(&eid_hex)));
        if !belongs_to_game {
            return;
        }
        if JesterContent::parse(&event.content).is_none() {
            return;
        }
        let live_my_pk = active_chess_pubkey_peek();
        merge_and_reconstruct(
            std::slice::from_ref(event),
            Some(eid),
            live_my_pk,
            true,
            game_events,
            observed_timestamps,
            game_state,
            terminal_game_over,
            viewer_role,
            start_event_id,
            head_event_id,
            last_move_at,
            abandonment_anchor_at,
            opponent_has_participated,
            white_player_pubkey,
            black_player_pubkey,
            opponent_pubkey,
            draw_offered_by_opponent,
            desync_warning,
            game_title,
        );
    });

    use_effect(use_reactive(
        (&event_id, &my_pubkey, &client_initialized),
        move |(next_event_id, next_my_pubkey, ready)| {
            if let Some(t) = poll_task.write().take() {
                t.cancel();
            }

            let stamp = guard.bump();
            let session_gen = crate::stores::auth_store::session_generation();
            let event_id_changed = *last_loaded_event_id.peek() != next_event_id;

            if event_id_changed {
                last_loaded_event_id.set(next_event_id);
                game_events.write().clear();
                observed_timestamps.write().clear();
                game_state.set(GameState::new_game());
                terminal_game_over.set(false);
                viewer_role.set(ViewerRole::Spectator);
                game_title.set(String::new());
                start_event_id.set(None);
                head_event_id.set(None);
                last_move_at.set(0);
                abandonment_anchor_at.set(0);
                opponent_has_participated.set(false);
                white_player_pubkey.set(None);
                black_player_pubkey.set(None);
                opponent_pubkey.set(None);
                publish_error.set(None);
                desync_warning.set(None);
                show_resign_confirm.set(false);
                draw_offered_by_opponent.set(false);
                is_loading.set(next_event_id.is_some());
            } else {
                // Same game, account or readiness changed: reset account-scoped UI immediately
                // and re-evaluate viewer role against any already-fetched events.
                viewer_role.set(ViewerRole::Spectator);
                opponent_pubkey.set(None);
                draw_offered_by_opponent.set(false);
                publish_error.set(None);
                show_resign_confirm.set(false);
                if !game_events.peek().is_empty() {
                    let _ = merge_and_reconstruct(
                        &[],
                        next_event_id,
                        next_my_pubkey,
                        false,
                        game_events,
                        observed_timestamps,
                        game_state,
                        terminal_game_over,
                        viewer_role,
                        start_event_id,
                        head_event_id,
                        last_move_at,
                        abandonment_anchor_at,
                        opponent_has_participated,
                        white_player_pubkey,
                        black_player_pubkey,
                        opponent_pubkey,
                        draw_offered_by_opponent,
                        desync_warning,
                        game_title,
                    );
                }
            }

            if !ready {
                return;
            }

            let Some(eid) = next_event_id else {
                is_loading.set(false);
                return;
            };

            let task = spawn(async move {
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
                    if guard.is_stale(stamp) || !crate::stores::auth_store::session_current(session_gen) {
                        return;
                    }
                }

                if guard.is_stale(stamp) || !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }

                let reconstructed_ok = merge_and_reconstruct(
                    &all_events,
                    Some(eid),
                    next_my_pubkey,
                    false,
                    game_events,
                    observed_timestamps,
                    game_state,
                    terminal_game_over,
                    viewer_role,
                    start_event_id,
                    head_event_id,
                    last_move_at,
                    abandonment_anchor_at,
                    opponent_has_participated,
                    white_player_pubkey,
                    black_player_pubkey,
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
                    if guard.is_stale(stamp) || !crate::stores::auth_store::session_current(session_gen) {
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
                        if guard.is_stale(stamp) || !crate::stores::auth_store::session_current(session_gen) {
                            return;
                        }
                    }
                    if !poll_events.is_empty()
                        && !guard.is_stale(stamp)
                        && crate::stores::auth_store::session_current(session_gen)
                    {
                        merge_and_reconstruct(
                            &poll_events,
                            Some(eid),
                            next_my_pubkey,
                            false,
                            game_events,
                            observed_timestamps,
                            game_state,
                            terminal_game_over,
                            viewer_role,
                            start_event_id,
                            head_event_id,
                            last_move_at,
                            abandonment_anchor_at,
                            opponent_has_participated,
                            white_player_pubkey,
                            black_player_pubkey,
                            opponent_pubkey,
                            draw_offered_by_opponent,
                            desync_warning,
                            game_title,
                        );
                    }
                }
            });
            poll_task.set(Some(task));
        },
    ));

    let perspective = match *viewer_role.read() {
        ViewerRole::BlackPlayer => rschess::Color::Black,
        _ => rschess::Color::White,
    };

    let white_pk = *white_player_pubkey.read();
    let black_pk = *black_player_pubkey.read();

    let on_move_cb = use_callback(move |san: String| {
        let mut game_state = game_state;
        let mut terminal_game_over = terminal_game_over;
        let mut head_event_id = head_event_id;
        let mut last_move_at = last_move_at;
        let mut abandonment_anchor_at = abandonment_anchor_at;
        let mut white_player_pubkey = white_player_pubkey;
        let mut black_player_pubkey = black_player_pubkey;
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
            || game_state.peek().head_is_game_over()
            || *terminal_game_over.peek()
        {
            return;
        }

        let start = *start_event_id.peek();
        let head = *head_event_id.peek();
        let opponent = *opponent_pubkey.peek();
        let (Some(start_eid), Some(head_eid)) = (start, head) else {
            publish_error.set(Some("Cannot publish move: missing game context".to_string()));
            return;
        };
        // Per Jester v0, ply 1 always emits `[start_id, start_id]`.
        let parent_eid = if current_moves == 0 {
            start_eid
        } else {
            head_eid
        };
        // Only ply 1 on an open challenge is allowed without a bound opponent.
        if opponent.is_none() && current_moves > 0 {
            publish_error.set(Some("Cannot publish move: opponent not bound yet".to_string()));
            return;
        }

        // Capture clean pre-move snapshot and pre-move history BEFORE applying `san`,
        // because `JesterContent::new_move` appends `san` onto the provided history.
        let (snapshot, pre_move_history) = {
            let gs = game_state.peek();
            (gs.snapshot(), gs.san_list().to_vec())
        };
        let prev_draw_offered = *draw_offered_by_opponent.peek();

        let (fen, is_over, is_checkmate, is_stalemate, game_result) = {
            let mut gs = game_state.write();
            if let Err(e) = gs.make_move_san(&san) {
                log::warn!("Rejected invalid local move '{}': {}", san, e);
                return;
            }
            (
                gs.head_fen(),
                gs.head_is_game_over(),
                gs.head_is_checkmate(),
                gs.head_is_stalemate(),
                gs.head_game_result(),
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

        let current_my_pk = active_chess_pubkey_peek();
        let session_gen = crate::stores::auth_store::session_generation();
        let move_stamp = guard.current();

        spawn(async move {
            if guard.is_stale(move_stamp) || !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match crate::stores::chess::publish::publish_move(
                &start_eid,
                &parent_eid,
                opponent.as_ref(),
                content,
            )
            .await
            {
                Ok(new_event_id) => {
                    if guard.is_stale(move_stamp)
                        || !crate::stores::auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    let now = crate::platform::timestamp::now_secs();
                    head_event_id.set(Some(new_event_id));
                    last_move_at.set(now);
                    abandonment_anchor_at.set(now);
                    if let Some(pk) = current_my_pk {
                        match role {
                            ViewerRole::WhitePlayer if white_player_pubkey.peek().is_none() => {
                                white_player_pubkey.set(Some(pk));
                            }
                            ViewerRole::BlackPlayer if black_player_pubkey.peek().is_none() => {
                                black_player_pubkey.set(Some(pk));
                            }
                            _ => {}
                        }
                    }
                    publish_error.set(None);
                }
                Err(e) => {
                    log::warn!("Failed to publish move: {}", e);
                    if guard.is_stale(move_stamp)
                        || !crate::stores::auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    game_state.write().restore_snapshot(snapshot);
                    draw_offered_by_opponent.set(prev_draw_offered);
                    publish_error.set(Some(format!("Failed to publish move: {}", e)));
                    return;
                }
            }

            if is_over {
                if guard.is_stale(move_stamp)
                    || !crate::stores::auth_store::session_current(session_gen)
                {
                    return;
                }
                let result_str = match game_result {
                    Some(r) => format!("{}", r),
                    None => "*".to_string(),
                };

                if !*terminal_game_over.peek() {
                    terminal_game_over.set(true);
                    let title = game_title.peek().clone();
                    game_title.set(format!("{} — Game Over: {}", title, result_str));
                }

                let (w_opt, b_opt) = match role {
                    ViewerRole::WhitePlayer => (current_my_pk, opponent),
                    ViewerRole::BlackPlayer => (opponent, current_my_pk),
                    ViewerRole::Spectator => return,
                };

                let white_name = w_opt
                    .as_ref()
                    .map(resolve_display_name)
                    .unwrap_or_else(|| "White".to_string());
                let black_name = b_opt
                    .as_ref()
                    .map(resolve_display_name)
                    .unwrap_or_else(|| "Black".to_string());
                let alt = format!("Chess: {} vs {} — {}", white_name, black_name, result_str);

                let tags = vec![
                    ("White".to_string(), white_name),
                    ("Black".to_string(), black_name),
                    ("Result".to_string(), result_str),
                ];

                let pgn_res = game_state.peek().to_pgn(tags);
                if let Ok(pgn_text) = pgn_res {
                    if guard.is_stale(move_stamp)
                        || !crate::stores::auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    let _ = crate::stores::chess::publish::publish_pgn_game(
                        pgn_text,
                        opponent,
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
            let start = *start_event_id.peek();
            let opponent = *opponent_pubkey.peek();
            let (Some(start_eid), Some(opp_pk)) = (start, opponent) else {
                publish_error.set(Some("Cannot offer draw: missing game context".to_string()));
                return;
            };
            let (fen, history) = {
                let gs = game_state.peek();
                (gs.head_fen(), gs.san_list().to_vec())
            };

            // Upstream Jester v0 compatible standalone draw offer (`content.kind = 2`,
            // single `start_event_id` `e`-tag — never a move event missing `"move"`).
            let content = JesterContent::new_draw_offer(&fen, &history);
            let session_gen = crate::stores::auth_store::session_generation();
            let action_stamp = guard.current();

            spawn(async move {
                if let Err(e) = crate::stores::chess::publish::publish_game_control(
                    &start_eid,
                    &opp_pk,
                    content,
                )
                .await
                    && !guard.is_stale(action_stamp)
                    && crate::stores::auth_store::session_current(session_gen)
                {
                    publish_error.set(Some(format!("Failed to offer draw: {}", e)));
                }
            });
        }
    };

    let on_claim_abandonment = {
        let mut game_title = game_title;
        let mut terminal_game_over = terminal_game_over;
        let mut publish_error = publish_error;
        move |_| {
            let start = *start_event_id.peek();
            let opponent = *opponent_pubkey.peek();
            let role = *viewer_role.peek();
            let (Some(start_eid), Some(opp_pk)) = (start, opponent) else {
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
            let (fen, history) = {
                let gs = game_state.peek();
                (gs.head_fen(), gs.san_list().to_vec())
            };

            let content = JesterContent::new_terminal(&fen, &history, win_result, "abandonment");
            let session_gen = crate::stores::auth_store::session_generation();
            let action_stamp = guard.current();
            spawn(async move {
                match crate::stores::chess::publish::publish_game_end(
                    &start_eid,
                    &opp_pk,
                    content,
                )
                .await
                {
                    Ok(_) => {
                        if guard.is_stale(action_stamp)
                            || !crate::stores::auth_store::session_current(session_gen)
                        {
                            return;
                        }
                        if !*terminal_game_over.peek() {
                            terminal_game_over.set(true);
                            let title = game_title.peek().clone();
                            game_title.set(format!("{} — Game Over: {}", title, win_result));
                        }
                    }
                    Err(e) => {
                        if !guard.is_stale(action_stamp)
                            && crate::stores::auth_store::session_current(session_gen)
                        {
                            publish_error.set(Some(format!("Failed to claim victory: {}", e)));
                        }
                    }
                }
            });
        }
    };

    let (top_pk, top_is_white, bottom_pk, bottom_is_white) = if perspective == rschess::Color::White
    {
        (black_pk, false, white_pk, true)
    } else {
        (white_pk, true, black_pk, false)
    };
    let top_is_turn = !is_game_over
        && ((top_is_white && side_to_move == rschess::Color::White)
            || (!top_is_white && side_to_move == rschess::Color::Black));
    let bottom_is_turn = !is_game_over
        && ((bottom_is_white && side_to_move == rschess::Color::White)
            || (!bottom_is_white && side_to_move == rschess::Color::Black));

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
                    // Top player info (opponent for players; Black for spectators)
                    ChessPlayerBar {
                        pubkey: top_pk,
                        is_white: top_is_white,
                        is_turn: top_is_turn,
                    }

                    // Board
                    ChessBoard {
                        game_state: game_state,
                        interactive: is_interactive && is_my_turn,
                        viewer_role: *viewer_role.read(),
                        perspective: perspective,
                        on_move: on_move_handler,
                    }

                    // Bottom player info (current player; White for spectators)
                    ChessPlayerBar {
                        pubkey: bottom_pk,
                        is_white: bottom_is_white,
                        is_turn: bottom_is_turn,
                    }

                    // Move history
                    div { class: "mt-4 rounded-2xl border border-border bg-card p-3.5",
                        h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground mb-2", "Moves" }
                        div { class: "text-sm text-foreground/90 font-mono leading-relaxed",
                            {
                                let movetext = game_state.read().head_movetext();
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
                                rsx! {
                                    button {
                                        class: "px-3 py-1.5 rounded-lg border border-amber-500/30 text-amber-600 dark:text-amber-400 text-xs hover:bg-amber-500/10 transition cursor-pointer",
                                        onclick: move |_| {
                                            let eid = crate::utils::nips::chess::parse_game_id(&game_id_for_resync)
                                                .and_then(|hex| EventId::from_hex(&hex).ok());
                                            let my_pk = active_chess_pubkey_peek();
                                            let session_gen = crate::stores::auth_store::session_generation();
                                            let action_stamp = guard.current();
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
                                                    if guard.is_stale(action_stamp)
                                                        || !crate::stores::auth_store::session_current(session_gen)
                                                    {
                                                        return;
                                                    }
                                                }
                                                if guard.is_stale(action_stamp)
                                                    || !crate::stores::auth_store::session_current(session_gen)
                                                {
                                                    return;
                                                }
                                                game_events.write().clear();
                                                merge_and_reconstruct(
                                                    &resync_events,
                                                    Some(event_id),
                                                    my_pk,
                                                    false,
                                                    game_events,
                                                    observed_timestamps,
                                                    game_state,
                                                    terminal_game_over,
                                                    viewer_role,
                                                    start_event_id,
                                                    head_event_id,
                                                    last_move_at,
                                                    abandonment_anchor_at,
                                                    opponent_has_participated,
                                                    white_player_pubkey,
                                                    black_player_pubkey,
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
                                        let mut terminal_game_over = terminal_game_over;
                                        let mut publish_error = publish_error;
                                        move |_| {
                                            let start = *start_event_id.peek();
                                            let opponent = *opponent_pubkey.peek();
                                            let (Some(start_eid), Some(opp_pk)) = (start, opponent) else {
                                                publish_error.set(Some("Cannot accept draw: missing game context".to_string()));
                                                return;
                                            };
                                            let (fen, history) = {
                                                let gs = game_state.peek();
                                                (gs.head_fen(), gs.san_list().to_vec())
                                            };

                                            let content = JesterContent::new_terminal(
                                                &fen,
                                                &history,
                                                "1/2-1/2",
                                                "draw_agreement",
                                            );

                                            draw_offered_by_opponent.set(false);
                                            let session_gen = crate::stores::auth_store::session_generation();
                                            let action_stamp = guard.current();
                                            spawn(async move {
                                                match crate::stores::chess::publish::publish_game_end(
                                                    &start_eid,
                                                    &opp_pk,
                                                    content,
                                                )
                                                .await
                                                {
                                                    Ok(_) => {
                                                        if guard.is_stale(action_stamp)
                                                            || !crate::stores::auth_store::session_current(session_gen)
                                                        {
                                                            return;
                                                        }
                                                        if !*terminal_game_over.peek() {
                                                            terminal_game_over.set(true);
                                                            let title = game_title.peek().clone();
                                                            game_title.set(format!("{} — Game Over: 1/2-1/2", title));
                                                        }
                                                    }
                                                    Err(e) => {
                                                        if !guard.is_stale(action_stamp)
                                                            && crate::stores::auth_store::session_current(session_gen)
                                                        {
                                                            draw_offered_by_opponent.set(true);
                                                            publish_error.set(Some(format!("Failed to accept draw: {}", e)));
                                                        }
                                                    }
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

                    // Actions (only once both players are seated; an unbound joiner interacts via the board)
                    div { class: "flex flex-wrap gap-2 mt-4",
                        if is_interactive && both_seats_bound {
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
                                        let mut terminal_game_over = terminal_game_over;
                                        let mut publish_error = publish_error;
                                        move |_| {
                                            show_resign_confirm.set(false);
                                            let start = *start_event_id.peek();
                                            let opponent = *opponent_pubkey.peek();
                                            let role = *viewer_role.peek();

                                            let (Some(start_eid), Some(opp_pk)) = (start, opponent) else {
                                                publish_error.set(Some("Cannot resign: missing game context".to_string()));
                                                return;
                                            };

                                            let result = match role {
                                                ViewerRole::WhitePlayer => "0-1",
                                                ViewerRole::BlackPlayer => "1-0",
                                                ViewerRole::Spectator => return,
                                            };

                                            let (fen, history) = {
                                                let gs = game_state.peek();
                                                (gs.head_fen(), gs.san_list().to_vec())
                                            };

                                            let end_content = JesterContent::new_terminal(
                                                &fen,
                                                &history,
                                                result,
                                                "resignation",
                                            );

                                            let session_gen = crate::stores::auth_store::session_generation();
                                            let action_stamp = guard.current();
                                            spawn(async move {
                                                match crate::stores::chess::publish::publish_game_end(
                                                    &start_eid,
                                                    &opp_pk,
                                                    end_content,
                                                )
                                                .await
                                                {
                                                    Ok(_) => {
                                                        if guard.is_stale(action_stamp)
                                                            || !crate::stores::auth_store::session_current(session_gen)
                                                        {
                                                            return;
                                                        }
                                                        if !*terminal_game_over.peek() {
                                                            terminal_game_over.set(true);
                                                            let title = game_title.peek().clone();
                                                            game_title.set(format!("{} — Game Over: {}", title, result));
                                                        }
                                                    }
                                                    Err(e) => {
                                                        if !guard.is_stale(action_stamp)
                                                            && crate::stores::auth_store::session_current(session_gen)
                                                        {
                                                            publish_error.set(Some(format!("Failed to resign: {}", e)));
                                                        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    fn sign_jester(keys: &Keys, content: &JesterContent, tags: Vec<Tag>, ts: u64) -> nostr::event::Event {
        EventBuilder::new(Kind::Custom(30), content.to_json())
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn spam_pruning_never_evicts_start_or_verified_move_chain() {
        let white = Keys::generate();
        let black = Keys::generate();
        let spammer = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(rschess::Color::White),
            vec![Tag::public_key(black.public_key())],
            100,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id)],
            110,
        );
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".to_string()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            120,
        );
        let mut stored = vec![start.clone(), m1.clone(), m2.clone()];
        for i in 0..50u64 {
            stored.push(sign_jester(
                &spammer,
                &JesterContent::new_move("", "Nf3", &["e4".to_string(), "e5".to_string()]),
                vec![Tag::event(start.id), Tag::event(m2.id)],
                200 + i,
            ));
        }

        prune_accumulated_game_events(&mut stored, Some(start.id), Some(white.public_key()), 10);
        assert_eq!(stored.len(), 10);
        assert!(stored.iter().any(|e| e.id == start.id));
        assert!(stored.iter().any(|e| e.id == m1.id));
        assert!(stored.iter().any(|e| e.id == m2.id));

        let reconstructed = crate::stores::chess::state_reconstructor::reconstruct_for_game(
            &stored,
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert_eq!(reconstructed.move_history, vec!["e4", "e5"]);
    }
}
