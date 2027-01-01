//! 3-tab panel (`Comments` · `Details` · `Creator`) shared by the desktop
//! docked right panel and the mobile bottom `Sheet`.
//!
//! Keeps Comments & Details tab subtrees mounted via CSS `hidden` while on the
//! same video so switching tabs preserves scroll position and unsent drafts.

use super::super::loaders::{format_count, load_verts_window_deep, VertsLoadResult};
use crate::components::icons::{
    CopyIcon, EditIcon, ExternalLinkIcon, EyeOffIcon, FilmIcon, FlagIcon, HashIcon, ListIcon,
    MessageCircleIcon, PlayIcon, ShieldIcon, SpinnerIcon, TrashIcon, UserIcon, XIcon, ZapIcon,
};
use crate::components::{
    CoordinateCommentsSection, Nip05Badge, ProfileTrustBadge, ResilientImage, UserAvatar,
};
use crate::hooks::{use_author_metadata, use_follow_action, use_stale_guard};
use crate::platform::clipboard::copy_to_clipboard;
use crate::stores::video_store::{
    VideoInteractionSummary, VertsFeedItem, VertsSessionSource,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::{format_relative_time_or, format_sats_compact, truncate_pubkey};
use crate::utils::nips::nip19_urls::{profile_route_id, video_route_id};
use crate::utils::video_kinds::{
    format_video_duration, parse_video_event, ParsedVideo, PlaybackPreference, VideoCreditTarget,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::Event;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashSet;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidePanelTab {
    Comments,
    Details,
    Creator,
}

#[component]
pub(crate) fn VertsSidePanelBody(
    event: Event,
    parsed: Rc<ParsedVideo>,
    interaction: VideoInteractionSummary,
    displayed_comments: usize,
    active_tab: SidePanelTab,
    pending_comment_reply: Signal<Option<Event>>,
    on_comment_count: EventHandler<usize>,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
    on_tab_change: EventHandler<SidePanelTab>,
    on_close: EventHandler<()>,
    on_open_composer: EventHandler<()>,
    on_open_save_list: EventHandler<()>,
    on_open_report: EventHandler<()>,
    on_open_zap: EventHandler<()>,
    on_edit_short: EventHandler<Event>,
    on_request_delete_short: EventHandler<Event>,
    on_hide_short: EventHandler<Event>,
    on_select_hashtag: EventHandler<String>,
    on_select_creator_video: EventHandler<(String, String, Vec<VertsFeedItem>, usize)>,
) -> Element {
    let toast = consume_toast();
    let nav = navigator();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let route_id = video_route_id(&event, &[]);
    let author_pk = event.pubkey.to_hex();
    let event_id_hex = event.id.to_hex();
    let is_own_short =
        auth_store::get_pubkey().is_some_and(|me| me.eq_ignore_ascii_case(&author_pk));
    let is_addressable_own = is_own_short && parsed.d_tag.is_some();

    let author_meta = use_author_metadata(author_pk.clone());
    let follow_action = use_follow_action(author_pk.clone());
    let creator_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let creator_picture = author_meta.read().as_ref().and_then(|m| m.picture.clone());
    let creator_about = author_meta.read().as_ref().and_then(|m| m.about.clone());
    let creator_nip05 = author_meta.read().as_ref().and_then(|m| m.nip05.clone());
    let creator_can_zap = author_meta
        .read()
        .as_ref()
        .is_some_and(|m| m.lud16.is_some() || m.lud06.is_some());

    // Lazy-loaded creator vertical video grid (only fetched when Creator tab opens).
    let mut creator_items: Signal<Vec<VertsFeedItem>> = use_signal(Vec::new);
    let mut creator_loading = use_signal(|| false);
    let mut creator_loaded_for: Signal<String> = use_signal(String::new);
    let creator_guard = use_stale_guard();
    let creator_tab_active = active_tab == SidePanelTab::Creator;
    use_effect(use_reactive(
        (&creator_tab_active, &author_pk),
        move |(is_creator_tab, pk)| {
            if !is_creator_tab || pk.is_empty() || *creator_loaded_for.peek() == pk {
                return;
            }
            creator_loaded_for.set(pk.clone());
            creator_loading.set(true);
            let tok = creator_guard.bump();
            let src = VertsSessionSource::Author {
                pubkey: pk,
                display_name: String::new(),
            };
            spawn(async move {
                if let VertsLoadResult::Ready(win) = load_verts_window_deep(&src, None, false).await
                    && !creator_guard.is_stale(tok)
                {
                    creator_items.set(win.items);
                }
                if !creator_guard.is_stale(tok) {
                    creator_loading.set(false);
                }
            });
        },
    ));

    rsx! {
        // Panel header with Comments (count) / Details / Creator tabs
        div { class: "px-4 py-3 border-b border-border flex items-center justify-between gap-2 shrink-0",
            div { class: "inline-flex items-center gap-1 p-0.5 rounded-full bg-muted",
                button {
                    r#type: "button",
                    class: if active_tab == SidePanelTab::Comments {
                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| on_tab_change.call(SidePanelTab::Comments),
                    span { "Comments" }
                    if displayed_comments > 0 {
                        span { class: "px-1.5 py-0.2 rounded-full bg-muted text-[10px] font-semibold tabular-nums",
                            "{format_count(displayed_comments)}"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: if active_tab == SidePanelTab::Details {
                        "px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                    } else {
                        "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| on_tab_change.call(SidePanelTab::Details),
                    "Details"
                }
                button {
                    r#type: "button",
                    class: if active_tab == SidePanelTab::Creator {
                        "px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                    } else {
                        "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| on_tab_change.call(SidePanelTab::Creator),
                    "Creator"
                }
            }
            button {
                r#type: "button",
                aria_label: "Close panel",
                class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |_| on_close.call(()),
                XIcon { class: "w-4 h-4".to_string() }
            }
        }

        // Scrollable content area (Comments kept mounted with `hidden` to preserve scroll/drafts)
        div { class: "flex-1 overflow-y-auto scrollbar-styled",
            div { class: if active_tab == SidePanelTab::Comments { "pb-6" } else { "hidden" },
                CoordinateCommentsSection {
                    root: event.clone(),
                    coordinate: event.coordinate(),
                    pending_reply: Some(pending_comment_reply),
                    on_count_change: Some(on_comment_count),
                    cached_muted_posts,
                    cached_blocked_users,
                    cached_muted_words,
                    trailing: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-full text-xs font-semibold hover:bg-primary/90 transition inline-flex items-center gap-1.5 cursor-pointer",
                            onclick: move |_| on_open_composer.call(()),
                            MessageCircleIcon { class: "w-3.5 h-3.5".to_string(), filled: false }
                            span { "Comment" }
                        }
                    }),
                }
            }

            if active_tab == SidePanelTab::Details {
                div { class: "p-4 space-y-5 text-sm",
                    div { class: "space-y-1.5",
                        h3 { class: "font-semibold text-base", "{parsed.display_title()}" }
                        if !parsed.description.trim().is_empty() {
                            p { class: "text-muted-foreground whitespace-pre-wrap break-words",
                                "{parsed.description}"
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-3 text-xs text-muted-foreground pt-1",
                            span { {format_relative_time_or(parsed.published_at, "just now")} }
                            if let Some(dur) = parsed.duration_secs.and_then(format_video_duration) {
                                span { "· {dur}" }
                            }
                            if let Some((w, h)) = parsed.dimensions {
                                span { "· {w}×{h}" }
                            }
                        }
                    }

                    // Engagement Stats Row
                    div { class: "grid grid-cols-4 gap-2 p-2.5 rounded-xl bg-muted/50 border border-border/60 text-center",
                        div {
                            p { class: "text-sm font-semibold tabular-nums", "{format_count(interaction.likes)}" }
                            p { class: "text-[11px] text-muted-foreground", "Likes" }
                        }
                        div {
                            p { class: "text-sm font-semibold tabular-nums", "{format_count(displayed_comments)}" }
                            p { class: "text-[11px] text-muted-foreground", "Comments" }
                        }
                        div {
                            p { class: "text-sm font-semibold tabular-nums", "{format_count(interaction.reposts)}" }
                            p { class: "text-[11px] text-muted-foreground", "Reposts" }
                        }
                        div {
                            p { class: "text-sm font-semibold tabular-nums",
                                if interaction.zap_sats > 0 {
                                    "{format_sats_compact(interaction.zap_sats)}"
                                } else if let Some(loops) = parsed.original_loops {
                                    "{format_count(loops as usize)}"
                                } else {
                                    "0"
                                }
                            }
                            p { class: "text-[11px] text-muted-foreground",
                                if interaction.zap_sats > 0 || parsed.original_loops.is_none() {
                                    "Sats"
                                } else {
                                    "Loops"
                                }
                            }
                        }
                    }

                    // Reposted By avatar strip
                    if !interaction.reposter_pubkeys.is_empty() {
                        div { class: "space-y-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Reposted By"
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                for pk in interaction.reposter_pubkeys.iter().take(10) {
                                    VertsReposterChip { key: "rp-{pk}", pubkey_hex: pk.clone() }
                                }
                            }
                        }
                    }

                    // Trust & Provenance Card (WoT + event-declared ProofMode / C2PA)
                    if parsed.provenance.is_some() || !is_own_short {
                        div { class: "p-3 rounded-xl bg-muted/40 border border-border/70 space-y-2",
                            div { class: "flex items-center justify-between gap-2",
                                div { class: "flex items-center gap-1.5 text-xs font-semibold",
                                    ShieldIcon { class: "w-4 h-4 text-primary".to_string() }
                                    span { "Trust & Provenance" }
                                }
                                ProfileTrustBadge {
                                    pubkey_hex: author_pk.clone(),
                                    is_own_profile: is_own_short,
                                    on_open_sheet: move |_| on_tab_change.call(SidePanelTab::Creator),
                                }
                            }
                            if let Some(ref prov) = parsed.provenance {
                                div { class: "flex flex-wrap gap-1.5 text-[11px]",
                                    if let Some(ref ver) = prov.verification {
                                        span { class: "px-2 py-0.5 rounded-full bg-background border border-border font-medium",
                                            "Declared: {ver}"
                                        }
                                    }
                                    if prov.has_proofmode {
                                        span { class: "px-2 py-0.5 rounded-full bg-background border border-border font-medium",
                                            "ProofMode tag present"
                                        }
                                    }
                                    if prov.has_c2pa {
                                        span { class: "px-2 py-0.5 rounded-full bg-background border border-border font-medium",
                                            "C2PA manifest tag"
                                        }
                                    }
                                    if prov.has_device_attestation {
                                        span { class: "px-2 py-0.5 rounded-full bg-background border border-border font-medium",
                                            "Device attestation tag"
                                        }
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    if prov.cryptographically_verified {
                                        "Cryptographically verified locally."
                                    } else {
                                        "Event-declared metadata (not cryptographically verified locally)."
                                    }
                                }
                            } else {
                                p { class: "text-[11px] text-muted-foreground",
                                    "No ProofMode or C2PA provenance tags attached to this event."
                                }
                            }
                        }
                    }

                    if !parsed.hashtags.is_empty() {
                        div { class: "space-y-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Topics"
                            }
                            div { class: "flex flex-wrap gap-1.5",
                                for tag in parsed.hashtags.iter() {
                                    {
                                        let t = tag.clone();
                                        rsx! {
                                            button {
                                                key: "dt-{tag}",
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition cursor-pointer",
                                                onclick: move |_| on_select_hashtag.call(t.clone()),
                                                HashIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                                                span { "{tag}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !parsed.credits.is_empty() {
                        div { class: "space-y-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Credits & References"
                            }
                            div { class: "space-y-1.5",
                                for (idx, credit) in parsed.credits.iter().enumerate() {
                                    {
                                        let target_route = match &credit.target {
                                            VideoCreditTarget::Person { pubkey_hex } => {
                                                crate::route_paths::address(&(profile_route_id(pubkey_hex)))
                                            }
                                            VideoCreditTarget::Video { coordinate } => {
                                                crate::route_paths::address(&(coordinate.clone()))
                                            }
                                            VideoCreditTarget::Event { event_id } => {
                                                crate::route_paths::address(&(event_id.clone()))
                                            }
                                        };
                                        rsx! {
                                            Link {
                                                key: "cred-{idx}",
                                                to: target_route,
                                                class: "flex items-center justify-between px-3 py-2 rounded-lg bg-muted/60 hover:bg-accent transition text-xs",
                                                span { class: "font-medium truncate", "{credit.label}" }
                                                ExternalLinkIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Actions list
                    div { class: "pt-3 border-t border-border space-y-1.5",
                        if is_addressable_own {
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                                onclick: {
                                    let ev_edit = event.clone();
                                    move |_| on_edit_short.call(ev_edit.clone())
                                },
                                EditIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                span { "Edit Short" }
                            }
                        }
                        if is_own_short && has_signer {
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left text-destructive transition cursor-pointer",
                                onclick: {
                                    let ev_del = event.clone();
                                    move |_| on_request_delete_short.call(ev_del.clone())
                                },
                                TrashIcon { class: "w-4 h-4".to_string() }
                                span { "Delete Short" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                            onclick: {
                                let ev_hide = event.clone();
                                move |_| on_hide_short.call(ev_hide.clone())
                            },
                            EyeOffIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            span { "Show less / Hide" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                            onclick: {
                                let addr = route_id.clone();
                                move |_| {
                                    let uri = format!("nostr:{addr}");
                                    spawn(async move {
                                        if copy_to_clipboard(&uri).await.is_ok() {
                                            toast.success("Copied Nostr link".to_string(), ToastOptions::new());
                                        }
                                    });
                                }
                            },
                            CopyIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            span { "Copy Nostr Link" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                            onclick: {
                                let addr = route_id.clone();
                                move |_| {
                                    nav.push(crate::route_paths::address(&(addr.clone())));
                                }
                            },
                            ExternalLinkIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            span { "Open Direct Permalink" }
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                                onclick: move |_| on_open_save_list.call(()),
                                ListIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                span { "Save to Video List" }
                            }
                            if !is_own_short {
                                button {
                                    r#type: "button",
                                    class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                                    onclick: {
                                        let eid = event_id_hex.clone();
                                        move |_| {
                                            let id = eid.clone();
                                            spawn(async move {
                                                match nostr_client::mute_post(id).await {
                                                    Ok(()) => toast.success("Muted short".to_string(), ToastOptions::new()),
                                                    Err(e) => toast.error(e, ToastOptions::new()),
                                                }
                                            });
                                        }
                                    },
                                    EyeOffIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    span { "Mute Short" }
                                }
                                button {
                                    r#type: "button",
                                    class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left text-destructive transition cursor-pointer",
                                    onclick: {
                                        let pk = author_pk.clone();
                                        move |_| {
                                            let target = pk.clone();
                                            spawn(async move {
                                                match nostr_client::block_user(target).await {
                                                    Ok(()) => toast.success("Blocked author".to_string(), ToastOptions::new()),
                                                    Err(e) => toast.error(e, ToastOptions::new()),
                                                }
                                            });
                                        }
                                    },
                                    EyeOffIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    span { "Block Author" }
                                }
                                button {
                                    r#type: "button",
                                    class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left text-destructive transition cursor-pointer",
                                    onclick: move |_| on_open_report.call(()),
                                    FlagIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    span { "Report Content" }
                                }
                            }
                        }
                    }
                }
            }

            if active_tab == SidePanelTab::Creator {
                div { class: "p-4 space-y-4 text-sm",
                    div { class: "flex items-start gap-3",
                        UserAvatar {
                            picture: creator_picture.clone(),
                            name: creator_name.clone(),
                            class: "w-14 h-14 rounded-full ring-2 ring-border shrink-0".to_string(),
                            author_pubkey: Some(author_pk.clone()),
                        }
                        div { class: "min-w-0 flex-1 space-y-1",
                            h3 { class: "font-semibold text-base truncate", "{creator_name}" }
                            if let Some(ref nip05) = creator_nip05 {
                                Nip05Badge { pubkey: author_pk.clone(), nip05: nip05.clone() }
                            }
                            ProfileTrustBadge {
                                pubkey_hex: author_pk.clone(),
                                is_own_profile: is_own_short,
                                on_open_sheet: move |_| {},
                            }
                        }
                    }
                    if let Some(ref bio) = creator_about
                        && !bio.trim().is_empty()
                    {
                        p { class: "text-xs text-muted-foreground whitespace-pre-wrap break-words line-clamp-4",
                            "{bio}"
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2",
                        if has_signer && !is_own_short {
                            button {
                                r#type: "button",
                                disabled: follow_action.disabled(),
                                class: if *follow_action.is_following.read() {
                                    "px-3.5 py-1.5 rounded-full border border-border hover:bg-accent text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer"
                                },
                                onclick: move |_| follow_action.toggle.call(()),
                                if *follow_action.is_following.read() { "Following" } else { "Follow" }
                            }
                        }
                        if creator_can_zap {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full border border-border hover:bg-accent text-xs font-medium transition cursor-pointer",
                                onclick: move |_| on_open_zap.call(()),
                                ZapIcon { class: "w-3.5 h-3.5 text-amber-500".to_string(), filled: false }
                                span { "Zap" }
                            }
                        }
                        Link {
                            to: crate::route_paths::address(&(profile_route_id(&author_pk))),
                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full border border-border hover:bg-accent text-xs font-medium transition",
                            UserIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Full Profile" }
                        }
                    }

                    // 3-column grid of creator's other vertical videos
                    div { class: "pt-3 border-t border-border space-y-2.5",
                        div { class: "flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            FilmIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "More Shorts" }
                        }
                        if *creator_loading.read() {
                            div { class: "py-8 flex items-center justify-center gap-2 text-xs text-muted-foreground",
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                span { "Loading creator shorts..." }
                            }
                        } else if creator_items.read().is_empty() {
                            p { class: "text-xs text-muted-foreground py-4",
                                "No other shorts found from this creator."
                            }
                        } else {
                            div { class: "grid grid-cols-3 gap-1.5",
                                {
                                    let all_items = creator_items.read().clone();
                                    let pk_copy = author_pk.clone();
                                    let name_copy = creator_name.clone();
                                    rsx! {
                                        for (idx, item) in all_items.iter().enumerate() {
                                            {
                                                let tile_parsed = parse_video_event(&item.event, PlaybackPreference::ShortLoop);
                                                let is_current = item.event.id == event.id;
                                                let list_clone = all_items.clone();
                                                let pk_click = pk_copy.clone();
                                                let name_click = name_copy.clone();
                                                rsx! {
                                                    button {
                                                        key: "ct-{item.event.id}",
                                                        r#type: "button",
                                                        class: if is_current {
                                                            "relative aspect-[9/16] rounded-lg overflow-hidden bg-muted ring-2 ring-primary cursor-pointer group"
                                                        } else {
                                                            "relative aspect-[9/16] rounded-lg overflow-hidden bg-muted hover:opacity-90 transition cursor-pointer group"
                                                        },
                                                        onclick: move |_| {
                                                            on_select_creator_video.call((
                                                                pk_click.clone(),
                                                                name_click.clone(),
                                                                list_clone.clone(),
                                                                idx,
                                                            ));
                                                        },
                                                        if let Some(ref thumb) = tile_parsed.thumbnail {
                                                            ResilientImage {
                                                                url: thumb.clone(),
                                                                alt: tile_parsed.display_title(),
                                                                class: "w-full h-full object-cover".to_string(),
                                                                blurhash: tile_parsed.blurhash.clone(),
                                                                thumbhash: tile_parsed.thumbhash.clone(),
                                                            }
                                                        } else {
                                                            div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                                                                PlayIcon { class: "w-5 h-5".to_string() }
                                                            }
                                                        }
                                                        if let Some(ref dur) = tile_parsed.formatted_duration {
                                                            span { class: "absolute bottom-1 right-1 px-1 py-0.5 rounded bg-black/75 text-[10px] font-medium text-white tabular-nums",
                                                                "{dur}"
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
                }
            }
        }
    }
}

#[component]
fn VertsReposterChip(pubkey_hex: String) -> Element {
    let meta = use_author_metadata(pubkey_hex.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey_hex));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    rsx! {
        Link {
            to: crate::route_paths::address(&(profile_route_id(&pubkey_hex))),
            class: "inline-flex items-center gap-1.5 px-2 py-1 rounded-full bg-muted hover:bg-accent text-xs transition max-w-[160px]",
            UserAvatar {
                picture: pic,
                name: name.clone(),
                class: "w-4 h-4 rounded-full shrink-0".to_string(),
                author_pubkey: Some(pubkey_hex),
            }
            span { class: "truncate", "{name}" }
        }
    }
}
