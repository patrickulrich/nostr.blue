//! Profile Badges Component
//!
//! Displays up to 8 accepted badges inline on a user's profile page with a
//! `+N` overflow pill opening a full showcase `Sheet` (and a subtle `Manage`
//! link on the user's own profile). Uses DB-first batched definition fetches.
use crate::components::badge_detail_modal::BadgeDetailModal;
use crate::components::icons::{AwardIcon, XIcon};
use crate::components::{Sheet, SheetContent, SheetDescription, SheetSide, SheetTitle};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip58::{self, BadgeDefinition};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;

const INLINE_BADGE_CAP: usize = 8;

/// Profile badges section component.
/// Renders nothing while loading or when empty (zero layout shift).
#[component]
pub fn ProfileBadgesSection(pubkey: String) -> Element {
    let mut badges = use_signal(Vec::<BadgeDefinition>::new);
    let mut selected_badge = use_signal(|| None::<BadgeDefinition>);
    let mut show_modal = use_signal(|| false);
    let mut show_overflow_sheet = use_signal(|| false);
    let guard = use_stale_guard();

    let canonical_hex = crate::utils::nips::nip19::parse_pubkey(&pubkey)
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|| pubkey.clone());
    let is_own_profile = auth_store::get_pubkey()
        .and_then(|p| crate::utils::nips::nip19::parse_pubkey(&p).map(|pk| pk.to_hex()))
        .map(|me| me == canonical_hex)
        .unwrap_or(false);

    use_effect(use_reactive(
        (&canonical_hex, &*nostr_client::CLIENT_INITIALIZED.read()),
        move |(pk, client_initialized)| {
            let stamp = guard.bump();
            badges.set(Vec::new());
            if !client_initialized {
                return;
            }
            spawn(async move {
                match nip58::fetch_profile_badges(&pk).await {
                    Ok(entries) if !entries.is_empty() => {
                        let coords: Vec<String> = entries
                            .iter()
                            .map(|e| e.definition_coordinate.clone())
                            .collect();
                        let defs = nip58::fetch_badges_by_coordinates_batch(&coords).await;
                        if guard.is_stale(stamp) {
                            return;
                        }
                        let ordered: Vec<BadgeDefinition> = entries
                            .into_iter()
                            .filter_map(|e| defs.get(&e.definition_coordinate).cloned())
                            .collect();
                        badges.set(ordered);
                    }
                    Ok(_) => {
                        if !guard.is_stale(stamp) {
                            badges.set(Vec::new());
                        }
                    }
                    Err(e) => {
                        crate::utils::log_fetch_error("profile badges", e);
                        if !guard.is_stale(stamp) {
                            badges.set(Vec::new());
                        }
                    }
                }
            });
        },
    ));

    let badge_list = badges.read().clone();
    if badge_list.is_empty() {
        return rsx! {};
    }
    let visible_inline = &badge_list[..badge_list.len().min(INLINE_BADGE_CAP)];
    let overflow_count = badge_list.len().saturating_sub(INLINE_BADGE_CAP);

    rsx! {
        div { class: "pb-2.5 px-4",
            div { class: "flex flex-wrap items-center gap-2",
                for badge in visible_inline.iter() {
                    BadgeThumbnail {
                        key: "{badge.coordinate}",
                        badge: badge.clone(),
                        on_click: move |b: BadgeDefinition| {
                            selected_badge.set(Some(b));
                            show_modal.set(true);
                        },
                    }
                }
                if overflow_count > 0 {
                    button {
                        r#type: "button",
                        class: "h-8 px-2.5 rounded-full bg-muted hover:bg-accent border border-border/70 text-xs font-semibold text-foreground transition cursor-pointer tabular-nums",
                        title: "View all {badge_list.len()} badges",
                        onclick: move |_| show_overflow_sheet.set(true),
                        "+{overflow_count}"
                    }
                }
                if is_own_profile {
                    Link {
                        to: Route::BadgesHome {},
                        class: "text-[11px] font-medium text-muted-foreground hover:text-blue-500 px-1.5 py-1 transition",
                        "Manage"
                    }
                }
            }
        }

        if *show_overflow_sheet.read() {
            Sheet {
                open: true,
                on_open_change: move |open: bool| {
                    if !open {
                        show_overflow_sheet.set(false);
                    }
                },
                SheetContent {
                    side: SheetSide::Bottom,
                    class: "bg-card max-h-[80vh] rounded-t-3xl border-t border-border p-5 flex flex-col gap-4".to_string(),
                    aria_label: "All profile badges",
                    div { class: "flex items-start justify-between gap-2 shrink-0",
                        div {
                            SheetTitle { class: "text-base font-bold",
                                "Badge Showcase ({badge_list.len()})"
                            }
                            SheetDescription { class: "text-xs text-muted-foreground",
                                "Verified NIP-58 badges accepted on this profile."
                            }
                        }
                        div { class: "flex items-center gap-2",
                            if is_own_profile {
                                Link {
                                    to: Route::BadgesHome {},
                                    onclick: move |_| show_overflow_sheet.set(false),
                                    class: "px-3 py-1.5 rounded-full bg-blue-500/12 text-blue-500 text-xs font-semibold hover:bg-blue-500/20 transition",
                                    "Manage"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| show_overflow_sheet.set(false),
                                XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                    div { class: "overflow-y-auto scrollbar-styled grid grid-cols-3 sm:grid-cols-4 gap-3",
                        for badge in badge_list.iter() {
                            {
                                let b = badge.clone();
                                rsx! {
                                    button {
                                        key: "ov-{badge.coordinate}",
                                        r#type: "button",
                                        class: "flex flex-col items-center gap-2 p-3 rounded-2xl bg-muted/40 hover:bg-accent border border-border/60 transition cursor-pointer",
                                        onclick: move |_| {
                                            show_overflow_sheet.set(false);
                                            selected_badge.set(Some(b.clone()));
                                            show_modal.set(true);
                                        },
                                        div { class: "w-14 h-14 rounded-xl bg-card border border-border/60 flex items-center justify-center p-1.5 overflow-hidden",
                                            if let Some(thumb) = badge.get_thumbnail().filter(|u| is_valid_http_url(u)) {
                                                img {
                                                    src: "{thumb}",
                                                    alt: "{badge.get_display_name()}",
                                                    class: "w-full h-full object-contain",
                                                }
                                            } else {
                                                AwardIcon { class: "w-6 h-6 text-blue-500".to_string() }
                                            }
                                        }
                                        span { class: "text-xs font-medium text-foreground text-center line-clamp-1 w-full",
                                            "{badge.get_display_name()}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if *show_modal.read()
            && let Some(badge) = selected_badge.read().clone()
        {
            BadgeDetailModal {
                badge: badge.clone(),
                award: None,
                is_own_badge: is_own_profile,
                is_accepted: true,
                on_close: move |_| {
                    show_modal.set(false);
                    selected_badge.set(None);
                },
                on_accept: move |_| {},
                on_reject: {
                    let badge_coord = badge.coordinate.clone();
                    move |_| {
                        let badge_coord = badge_coord.clone();
                        spawn(async move {
                            match nip58::reject_badge(&badge_coord).await {
                                Ok(_) => {
                                    let mut current = badges.read().clone();
                                    current.retain(|b| b.coordinate != badge_coord);
                                    badges.set(current);
                                    show_modal.set(false);
                                    selected_badge.set(None);
                                }
                                Err(e) => {
                                    log::error!("Failed to reject badge: {}", e);
                                    show_modal.set(false);
                                    selected_badge.set(None);
                                }
                            }
                        });
                    }
                },
            }
        }
    }
}

#[component]
fn BadgeThumbnail(badge: BadgeDefinition, on_click: EventHandler<BadgeDefinition>) -> Element {
    let badge_clone = badge.clone();
    rsx! {
        button {
            r#type: "button",
            class: "w-8 h-8 rounded-full overflow-hidden ring-1 ring-border hover:ring-2 hover:ring-blue-500 transition-all cursor-pointer bg-card",
            title: "{badge.get_display_name()}",
            onclick: move |_| on_click.call(badge_clone.clone()),
            if let Some(thumb) = badge.get_thumbnail().filter(|u| is_valid_http_url(u)) {
                img {
                    src: "{thumb}",
                    alt: "{badge.get_display_name()}",
                    class: "w-full h-full object-cover",
                }
            } else {
                div { class: "w-full h-full bg-blue-500/12 flex items-center justify-center text-blue-500",
                    AwardIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}
