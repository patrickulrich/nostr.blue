//! NIP-58 Badge Awarding Studio (`BadgeAwardSheet`).
//!
//! Lets a badge creator search profiles or paste `npub1...`/`nprofile1...`/hex
//! pubkeys, stage multiple recipients as removable chips, and publish a single
//! `kind 8` (`Kind::BadgeAward`) event with an explicit in-flight submission guard.
use crate::components::icons::{AwardIcon, CheckCircleIcon, PlusIcon, SearchIcon, XIcon};
use crate::components::{
    Sheet, SheetContent, SheetDescription, SheetSide, SheetTitle, UserAvatar,
};
use crate::stores::profiles;
use crate::utils::nip58::{self, BadgeDefinition};
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::PublicKey;
use std::time::Duration;

#[component]
pub fn BadgeAwardSheet(
    badge: BadgeDefinition,
    on_close: EventHandler<()>,
    #[props(default)] on_awarded: Option<EventHandler<usize>>,
) -> Element {
    let toast = consume_toast();
    let mut query = use_signal(String::new);
    let mut recipients = use_signal(Vec::<PublicKey>::new);
    let mut input_error = use_signal(|| None::<String>);

    let mut is_submitting = use_signal(|| false);
    let mut submit_error = use_signal(|| None::<String>);

    let q_trimmed = query.read().trim().to_string();
    let parsed_direct_pk = crate::utils::nips::nip19::parse_pubkey(&q_trimmed);
    let cached_matches: Vec<(PublicKey, String, Option<String>)> = if q_trimmed.len() >= 2
        && parsed_direct_pk.is_none()
    {
        let q_lower = q_trimmed.to_lowercase();
        let staged = recipients.read().clone();
        let cache = profiles::PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache
            .iter()
            .filter_map(|(pk_hex, profile)| {
                let pk = PublicKey::from_hex(pk_hex).ok()?;
                if staged.contains(&pk) {
                    return None;
                }
                let display = profile
                    .display_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| profile.name.as_deref().filter(|s| !s.trim().is_empty()))?
                    .to_string();
                let nip05_hit = profile
                    .nip05
                    .as_deref()
                    .map(|n| n.to_lowercase().contains(&q_lower))
                    .unwrap_or(false);
                let name_hit = profile
                    .name
                    .as_deref()
                    .map(|n| n.to_lowercase().contains(&q_lower))
                    .unwrap_or(false);
                if display.to_lowercase().contains(&q_lower) || name_hit || nip05_hit {
                    Some((pk, display, profile.picture.clone()))
                } else {
                    None
                }
            })
            .take(8)
            .collect()
    } else {
        Vec::new()
    };

    let mut stage_pubkey = move |pk: PublicKey| {
        let mut list = recipients.read().clone();
        if !list.contains(&pk) {
            list.push(pk);
            recipients.set(list);
        }
        query.set(String::new());
        input_error.set(None);
    };

    let mut try_add_direct = move || {
        let raw = query.read().trim().to_string();
        if raw.is_empty() {
            return;
        }
        if let Some(pk) = crate::utils::nips::nip19::parse_pubkey(&raw) {
            stage_pubkey(pk);
        } else {
            input_error.set(Some(
                "Select a profile below or paste a valid npub1 / nprofile1 / hex pubkey."
                    .to_string(),
            ));
        }
    };

    let staged_list = recipients.read().clone();
    let is_pending = *is_submitting.read();
    let action_err = submit_error.read().clone();

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |open: bool| {
                if !open && !is_pending {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "bg-card max-h-[85vh] rounded-t-3xl border-t border-border p-5 flex flex-col gap-4".to_string(),
                aria_label: "Award badge",
                // Header
                div { class: "flex items-start justify-between gap-3 shrink-0",
                    div { class: "flex items-center gap-3 min-w-0",
                        div { class: "w-11 h-11 rounded-xl bg-muted border border-border/60 overflow-hidden flex items-center justify-center shrink-0",
                            if let Some(img) = badge.get_thumbnail().filter(|u| is_valid_http_url(u)) {
                                img {
                                    src: "{img}",
                                    alt: "{badge.get_display_name()}",
                                    class: "w-full h-full object-contain p-1",
                                }
                            } else {
                                AwardIcon { class: "w-5 h-5 text-blue-500".to_string() }
                            }
                        }
                        div { class: "min-w-0",
                            SheetTitle { class: "text-base font-bold truncate",
                                "Award \"{badge.get_display_name()}\""
                            }
                            SheetDescription { class: "text-xs text-muted-foreground",
                                "Publishes a NIP-58 Kind 8 badge award signed by you."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                        aria_label: "Close",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Recipient search / paste input
                div { class: "space-y-2 shrink-0",
                    div { class: "flex gap-2",
                        div { class: "relative flex-1",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                class: "w-full pl-9 pr-3 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                r#type: "text",
                                placeholder: "Search name/NIP-05 or paste npub1…",
                                value: "{query}",
                                oninput: move |e| {
                                    query.set(e.value());
                                    input_error.set(None);
                                },
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter {
                                        e.prevent_default();
                                        try_add_direct();
                                    }
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl bg-muted hover:bg-accent text-xs font-semibold inline-flex items-center gap-1 transition cursor-pointer shrink-0",
                            onclick: move |_| try_add_direct(),
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                            "Add"
                        }
                    }
                    if let Some(err) = input_error.read().as_ref() {
                        p { class: "text-xs text-destructive", "{err}" }
                    }
                }

                // Direct npub match or cached profile search results
                if let Some(direct_pk) = parsed_direct_pk {
                    if !staged_list.contains(&direct_pk) {
                        {
                            let pk_hex = direct_pk.to_hex();
                            let prof = profiles::get_profile(&pk_hex);
                            let name = prof
                                .as_ref()
                                .and_then(profiles::display_name_or_name)
                                .unwrap_or_else(|| truncate_pubkey(&pk_hex));
                            let pic = prof.and_then(|m| m.picture);
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "w-full px-3 py-2 rounded-xl bg-blue-500/10 border border-blue-500/30 flex items-center justify-between gap-2 text-left hover:bg-blue-500/15 transition cursor-pointer shrink-0",
                                    onclick: move |_| stage_pubkey(direct_pk),
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        UserAvatar {
                                            picture: pic,
                                            name: name.clone(),
                                            class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                        }
                                        div { class: "min-w-0",
                                            div { class: "text-sm font-semibold truncate", "{name}" }
                                            div { class: "text-[11px] font-mono text-muted-foreground truncate", "{truncate_pubkey(&pk_hex)}" }
                                        }
                                    }
                                    span { class: "text-xs font-semibold text-blue-500 shrink-0", "+ Add" }
                                }
                            }
                        }
                    }
                } else if !cached_matches.is_empty() {
                    div { class: "overflow-y-auto scrollbar-styled max-h-44 rounded-xl border border-border/60 divide-y divide-border/50 shrink-0",
                        for (pk, name, pic) in cached_matches {
                            button {
                                key: "cand-{pk.to_hex()}",
                                r#type: "button",
                                class: "w-full px-3 py-2 flex items-center justify-between gap-2 hover:bg-accent text-left transition cursor-pointer",
                                onclick: move |_| stage_pubkey(pk),
                                div { class: "flex items-center gap-2.5 min-w-0",
                                    UserAvatar {
                                        picture: pic,
                                        name: name.clone(),
                                        class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                    }
                                    span { class: "text-sm font-medium truncate", "{name}" }
                                }
                                PlusIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            }
                        }
                    }
                }

                // Staged recipients chips
                div { class: "flex-1 min-h-0 overflow-y-auto scrollbar-styled space-y-2",
                    div { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wider",
                        "Recipients ({staged_list.len()})"
                    }
                    if staged_list.is_empty() {
                        p { class: "text-xs text-muted-foreground py-3",
                            "Add one or more Nostr users to award this badge."
                        }
                    } else {
                        div { class: "flex flex-wrap gap-2",
                            for pk in staged_list.iter().copied() {
                                {
                                    let hex = pk.to_hex();
                                    let prof = profiles::get_profile(&hex);
                                    let name = prof
                                        .as_ref()
                                        .and_then(profiles::display_name_or_name)
                                        .unwrap_or_else(|| truncate_pubkey(&hex));
                                    let pic = prof.and_then(|m| m.picture);
                                    rsx! {
                                        span {
                                            key: "rcp-{hex}",
                                            class: "inline-flex items-center gap-1.5 pl-1.5 pr-2.5 py-1 rounded-full bg-muted border border-border/70 text-xs font-medium",
                                            UserAvatar {
                                                picture: pic,
                                                name: name.clone(),
                                                class: "w-5 h-5 rounded-full shrink-0".to_string(),
                                            }
                                            span { class: "max-w-[10rem] truncate", "{name}" }
                                            button {
                                                r#type: "button",
                                                class: "text-muted-foreground hover:text-foreground cursor-pointer",
                                                aria_label: "Remove recipient",
                                                onclick: move |_| {
                                                    let mut next = recipients.read().clone();
                                                    next.retain(|x| *x != pk);
                                                    recipients.set(next);
                                                },
                                                XIcon { class: "w-3 h-3".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(err) = action_err {
                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/20 text-xs text-destructive shrink-0",
                        "{err}"
                    }
                }

                // Footer submit row
                div { class: "flex items-center justify-end gap-2 pt-3 border-t border-border/60 shrink-0",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                        disabled: is_pending,
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-5 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                        disabled: staged_list.is_empty() || is_pending,
                        onclick: {
                            let coord = badge.coordinate.clone();
                            move |_| {
                                if *is_submitting.peek() {
                                    return;
                                }
                                let pks = recipients.peek().clone();
                                if pks.is_empty() {
                                    return;
                                }
                                is_submitting.set(true);
                                submit_error.set(None);
                                let coord = coord.clone();
                                spawn(async move {
                                    let count = pks.len();
                                    match nip58::award_badge(&coord, pks).await {
                                        Ok(_) => {
                                            is_submitting.set(false);
                                            toast.success(
                                                format!("Badge awarded to {count} recipient(s)"),
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            );
                                            if let Some(cb) = on_awarded {
                                                cb.call(count);
                                            }
                                            on_close.call(());
                                        }
                                        Err(e) => {
                                            submit_error.set(Some(e.to_string()));
                                            is_submitting.set(false);
                                        }
                                    }
                                });
                            }
                        },
                        if is_pending {
                            span { class: "w-3.5 h-3.5 border-2 border-white border-t-transparent rounded-full animate-spin" }
                            "Publishing Award..."
                        } else {
                            CheckCircleIcon { class: "w-4 h-4".to_string() }
                            "Award to {staged_list.len()} User(s)"
                        }
                    }
                }
            }
        }
    }
}
