//! Opt-in dismissible Top-Comment loop overlay for `/videos/verts`.
//!
//! Appears near the top of the video frame after a short completes one loop
//! when `VideoSettings::verts_show_top_comment` is enabled (mutually exclusive
//! with Auto-Advance). Ranks NIP-22 `kind 1111` / `kind 1` replies preferring
//! trusted Web-of-Trust authors, then most recent substantive comment.

use crate::components::icons::{MessageCircleIcon, XIcon};
use crate::components::UserAvatar;
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::stores::video_store::is_event_muted_or_blocked_peek;
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, SingleLetterTag};
use std::collections::HashSet;

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsTopCommentOverlayProps {
    pub event: Event,
    pub visible: bool,
    pub on_open_comments: EventHandler<()>,
    pub on_dismiss: EventHandler<()>,
}

async fn fetch_top_comment_for_short(root: &Event) -> Option<Event> {
    let kinds = [Kind::Comment, Kind::TextNote];
    let mut filters = vec![Filter::new().kinds(kinds).event(root.id).limit(40)];
    if let Some(coord) = root.coordinate() {
        let coord_str = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        );
        filters.push(
            Filter::new()
                .kinds(kinds)
                .custom_tag(SingleLetterTag::LOWERCASE_A, coord_str)
                .limit(40),
        );
    }

    let mut raw: Vec<Event> = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        for f in &filters {
            if let Ok(db_evs) = client.database().query(f.clone()).await {
                raw.extend(db_evs);
            }
        }
    }
    if let Ok(net_evs) = nostr_client::fetch(filters, nostr_client::FetchProfile::Fast).await {
        raw.extend(net_evs);
    }

    let mut seen: HashSet<EventId> = HashSet::new();
    let mut best: Option<(u8, u64, Event)> = None;
    for ev in raw {
        if ev.id == root.id || !seen.insert(ev.id) {
            continue;
        }
        let body = ev.content.trim();
        if body.is_empty() || is_event_muted_or_blocked_peek(&ev) {
            continue;
        }
        let pk_hex = ev.pubkey.to_hex();
        let trust_rank = if wot_store::is_known_or_trusted(&pk_hex) {
            2
        } else {
            1
        };
        let ts = ev.created_at.as_secs();
        let replace = match &best {
            None => true,
            Some((best_rank, best_ts, _)) => {
                trust_rank > *best_rank || (trust_rank == *best_rank && ts > *best_ts)
            }
        };
        if replace {
            best = Some((trust_rank, ts, ev));
        }
    }
    best.map(|(_, _, ev)| ev)
}

#[component]
pub(crate) fn VertsTopCommentOverlay(props: VertsTopCommentOverlayProps) -> Element {
    let mut top_comment: Signal<Option<Event>> = use_signal(|| None);
    let mut loaded_for_id: Signal<String> = use_signal(String::new);
    let fetch_guard = use_stale_guard();

    let ev_id_hex = props.event.id.to_hex();
    let ev_for_effect = props.event.clone();
    let is_visible = props.visible;
    use_effect(use_reactive(
        (&is_visible, &ev_id_hex),
        move |(vis, id_hex)| {
            if *loaded_for_id.peek() != id_hex {
                top_comment.set(None);
                loaded_for_id.set(String::new());
            }
            if !vis || id_hex.is_empty() || *loaded_for_id.peek() == id_hex {
                return;
            }
            loaded_for_id.set(id_hex);
            let target = ev_for_effect.clone();
            let token = fetch_guard.bump();
            spawn(async move {
                let picked = fetch_top_comment_for_short(&target).await;
                if !fetch_guard.is_stale(token) {
                    top_comment.set(picked);
                }
            });
        },
    ));

    let comment_opt = top_comment.read().clone();
    let author_pk = comment_opt
        .as_ref()
        .filter(|_| props.visible)
        .map(|c| c.pubkey.to_hex())
        .unwrap_or_default();
    let author_meta = use_author_metadata(author_pk.clone());

    if !props.visible {
        return rsx! {};
    }
    let Some(comment) = comment_opt else {
        return rsx! {};
    };

    let author_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let author_pic = author_meta.read().as_ref().and_then(|m| m.picture.clone());
    let excerpt = comment.content.trim().to_string();

    rsx! {
        div {
            class: "absolute top-16 inset-x-3 z-25 flex justify-center pointer-events-none",
            "data-verts-no-swipe": "",
            div {
                class: "pointer-events-auto max-w-sm w-full px-3 py-2 rounded-2xl bg-black/70 hover:bg-black/80 border border-white/15 backdrop-blur-md shadow-xl flex items-start gap-2.5 text-left transition",
                onclick: move |e| {
                    e.stop_propagation();
                    props.on_open_comments.call(());
                },
                UserAvatar {
                    picture: author_pic,
                    name: author_name.clone(),
                    class: "w-6 h-6 rounded-full shrink-0 mt-0.5".to_string(),
                    author_pubkey: Some(author_pk),
                }
                div { class: "min-w-0 flex-1",
                    div { class: "flex items-center gap-1.5 text-[11px] text-white/75",
                        MessageCircleIcon { class: "w-3 h-3 text-primary shrink-0".to_string(), filled: false }
                        span { class: "font-semibold text-white truncate", "{author_name}" }
                        span { class: "text-white/50 shrink-0", "· Top comment" }
                    }
                    p { class: "text-xs text-white/95 line-clamp-2 break-words mt-0.5",
                        "{excerpt}"
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Dismiss top comment",
                    class: "p-1 rounded-full text-white/60 hover:text-white hover:bg-white/15 transition shrink-0 cursor-pointer",
                    onclick: move |e| {
                        e.stop_propagation();
                        props.on_dismiss.call(());
                    },
                    XIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }
        }
    }
}
