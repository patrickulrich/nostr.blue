use crate::components::chess::ChessBoard;
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::ReplyComposer;
use crate::hooks::{use_comment_thread, use_mute_block_cache};
use crate::stores::chess::game_state::GameState;
use crate::stores::chess::types::ViewerRole;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Filter, Kind};
use std::time::Duration;

fn pgn_tag_value(tags: &[(String, String)], key: &str) -> Option<String> {
    tags.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

async fn fetch_chess_pgn_by_id(
    event_id: EventId,
) -> Result<Option<NostrEvent>, String> {
    let filter = Filter::new()
        .id(event_id)
        .kind(Kind::Custom(64))
        .limit(1);

    let events = crate::stores::nostr_client::fetching::fetch_chess_events(
        filter.clone(),
        Duration::from_secs(10),
    )
    .await
    .map_err(|e| format!("Failed to fetch chess game: {}", e))?;

    if !events.is_empty() {
        return Ok(events.into_iter().next());
    }

    let fallback =
        crate::stores::nostr_client::fetching::fetch_events_from_connected_relays(
            filter,
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| format!("Failed to fetch from connected relays: {}", e))?;

    Ok(fallback.into_iter().next())
}

#[component]
pub fn ChessPgnViewer(note_id: String) -> Element {
    let mut chess_event = use_signal(|| None::<NostrEvent>);
    let mut game_state: Signal<GameState> = use_signal(GameState::new_game);
    let mut pgn_headers: Signal<Vec<(String, String)>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut show_comment_composer = use_signal(|| false);
    let guard = crate::hooks::use_stale_guard::use_stale_guard();
    let thread = use_comment_thread(use_memo(move || {
        chess_event.read().clone().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&note_id, &client_initialized),
        move |(note_id, initialized)| {
            if !initialized {
                return;
            }
            let stamp = guard.bump();
            loading.set(true);
            error.set(None);
            chess_event.set(None);
            spawn(async move {
                let resolved_id = crate::utils::nips::chess::parse_game_id(&note_id)
                    .and_then(|hex| EventId::from_hex(&hex).ok());
                let Some(eid) = resolved_id else {
                    if !guard.is_stale(stamp) {
                        error.set(Some("Invalid note ID".to_string()));
                        loading.set(false);
                    }
                    return;
                };
                match fetch_chess_pgn_by_id(eid).await {
                    Ok(Some(event)) => {
                        if guard.is_stale(stamp) {
                            return;
                        }
                        match GameState::from_pgn(&event.content) {
                            Ok((gs, tags)) => {
                                game_state.set(gs);
                                pgn_headers.set(tags);
                                chess_event.set(Some(event));
                            }
                            Err(e) => error.set(Some(e)),
                        }
                        loading.set(false);
                    }
                    Ok(None) => {
                        if !guard.is_stale(stamp) {
                            // Leave `error` as `None` so `ViewerShell` renders `ViewerNotFound`.
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if !guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let headers = pgn_headers.read();
    let white = pgn_tag_value(&headers, "White").unwrap_or_else(|| "?".to_string());
    let black = pgn_tag_value(&headers, "Black").unwrap_or_else(|| "?".to_string());
    let result_str = pgn_tag_value(&headers, "Result").unwrap_or_else(|| "*".to_string());
    let event_name = pgn_tag_value(&headers, "Event");
    let date = pgn_tag_value(&headers, "Date");
    drop(headers);

    let content = chess_event.read().clone().map(|event| {
        let root = event.clone();
        rsx! {
            // Metadata
            div { class: "p-4 space-y-4",
                div { class: "rounded-xl border border-border bg-card p-3 space-y-1",
                    if let Some(name) = event_name.clone() {
                        p { class: "text-sm font-medium text-foreground", {name} }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-sm text-foreground", "{white} vs {black}" }
                        span { class: "text-sm font-mono text-muted-foreground", {result_str.clone()} }
                    }
                    if let Some(d) = date.clone() {
                        p { class: "text-xs text-muted-foreground", {d} }
                    }
                }

                // Board
                ChessBoard {
                    game_state: game_state,
                    interactive: false,
                    viewer_role: ViewerRole::Spectator,
                    perspective: rschess::Color::White,
                    on_move: None,
                }

                // Move navigation
                div { class: "flex items-center justify-center gap-2",
                    button {
                        class: "px-3 py-1.5 rounded-lg border border-border text-sm hover:bg-accent transition disabled:opacity-30",
                        disabled: game_state.read().pointer() == 0,
                        onclick: move |_| { game_state.write().go_to_start(); },
                        "\u{23EE}"
                    }
                    button {
                        class: "px-3 py-1.5 rounded-lg border border-border text-sm hover:bg-accent transition disabled:opacity-30",
                        disabled: game_state.read().pointer() == 0,
                        onclick: move |_| { game_state.write().step_back(); },
                        "\u{25C0}"
                    }
                    span { class: "text-xs text-muted-foreground min-w-[3rem] text-center",
                        {
                            let gs = game_state.read();
                            format!("{}/{}", gs.pointer(), gs.total_moves())
                        }
                    }
                    button {
                        class: "px-3 py-1.5 rounded-lg border border-border text-sm hover:bg-accent transition disabled:opacity-30",
                        disabled: game_state.read().pointer() >= game_state.read().total_moves(),
                        onclick: move |_| { game_state.write().step_forward(); },
                        "\u{25B6}"
                    }
                    button {
                        class: "px-3 py-1.5 rounded-lg border border-border text-sm hover:bg-accent transition disabled:opacity-30",
                        disabled: game_state.read().pointer() >= game_state.read().total_moves(),
                        onclick: move |_| { game_state.write().go_to_end(); },
                        "\u{23ED}"
                    }
                }

                // Moves
                div { class: "mt-2 rounded-xl border border-border bg-card p-3",
                    h3 { class: "text-sm font-medium text-foreground mb-2", "Moves" }
                    pre { class: "text-xs text-muted-foreground whitespace-pre-wrap font-mono leading-relaxed",
                        { game_state.read().movetext() }
                    }
                }
            }
            CommentThreadSection {
                thread,
                root,
                reply_root: None,
                cached_muted_posts: cached_muted_posts.read().clone(),
                cached_blocked_users: cached_blocked_users.read().clone(),
                cached_muted_words: cached_muted_words.read().clone(),
                trailing: rsx! {
                    button {
                        class: "px-3 py-1.5 text-sm rounded-lg border border-border hover:bg-accent transition",
                        onclick: move |_| show_comment_composer.set(true),
                        "Reply"
                    }
                },
            }
            if *show_comment_composer.read() {
                ReplyComposer {
                    target: event.clone(),
                    root_event: None,
                    on_close: move |_| show_comment_composer.set(false),
                    on_success: move |reply_event: NostrEvent| {
                        show_comment_composer.set(false);
                        thread.add.call(reply_event);
                    },
                }
            }
        }
    });
    rsx! {
        ViewerShell {
            back_to: crate::routes::Route::GamesHub {},
            back_label: "Back to Games".to_string(),
            title: "\u{265F} Chess Game".to_string(),
            what: "chess game".to_string(),
            not_found_picture: "\u{265F}".to_string(),
            loading,
            error,
            content,
        }
    }
}
