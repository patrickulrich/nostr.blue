//! Poll Results Breakdown Sheet (`PollResultsSheet`).
//!
//! Works for both NIP-88 standard polls (`kind 1068`) and Zap Polls (`kind 6969`):
//! - Option filter pills (`All`, plus per-option pills with vote count / sats)
//! - WoT-first sorted voter list (`UserAvatar`, display name, `WotAuthorCue`,
//!   chosen option badge(s), sats amount for zap polls)
//! - Tally integrity footer (verified / unique voters / pending / rejected / truncated)
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{BarChartIcon, ShieldIcon, XIcon, ZapIcon};
use crate::components::{
    Sheet, SheetContent, SheetDescription, SheetSide, SheetTitle, UserAvatar, WotAuthorCue,
};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::utils::format::{format_relative_time_or, format_sats_compact};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct PollResultsOption {
    pub id: String,
    pub label: String,
    pub vote_count: usize,
    pub sats: Option<u64>,
    pub percentage: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PollVoterEntry {
    pub pubkey_hex: String,
    pub option_ids: Vec<String>,
    pub sats: Option<u64>,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PollTallyIntegrity {
    pub verified_votes: usize,
    pub unique_voters: usize,
    pub pending: usize,
    pub rejected: usize,
    pub truncated: bool,
    pub is_zap_poll: bool,
}

/// Trust priority for sorting voters in `PollResultsSheet` (lower = higher priority).
fn voter_trust_rank(pubkey_hex: &str) -> u8 {
    if nostr_client::get_cached_pubkey()
        .ok()
        .is_some_and(|me| me.to_hex().eq_ignore_ascii_case(pubkey_hex))
    {
        return 0;
    }
    if nostr_client::is_following_cached(pubkey_hex) {
        return 1;
    }
    if wot_store::is_known_or_trusted(pubkey_hex) {
        return 2;
    }
    3
}

#[component]
pub fn PollResultsSheet(
    title: String,
    options: Vec<PollResultsOption>,
    voters: Vec<PollVoterEntry>,
    integrity: PollTallyIntegrity,
    on_close: EventHandler<()>,
) -> Element {
    let mut selected_option = use_signal(|| None::<String>);

    let option_labels: HashMap<String, String> = options
        .iter()
        .map(|o| (o.id.clone(), o.label.clone()))
        .collect();

    let active_opt = selected_option.read().clone();
    let mut filtered_voters: Vec<PollVoterEntry> = voters
        .iter()
        .filter(|v| match &active_opt {
            Some(opt_id) => v.option_ids.iter().any(|id| id == opt_id),
            None => true,
        })
        .cloned()
        .collect();

    // Sort WoT-first, then highest sats (for zap polls), then most recent vote.
    filtered_voters.sort_compact_by(|a, b| {
        voter_trust_rank(&a.pubkey_hex)
            .cmp(&voter_trust_rank(&b.pubkey_hex))
            .then_with(|| b.sats.unwrap_or(0).cmp(&a.sats.unwrap_or(0)))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |open: bool| {
                if !open {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "bg-card max-h-[82vh] rounded-t-3xl border-t border-border p-5 flex flex-col gap-4".to_string(),
                aria_label: "Poll results breakdown",
                // Header
                div { class: "flex items-start justify-between gap-3 shrink-0",
                    div { class: "min-w-0 space-y-1",
                        div { class: "flex items-center gap-2",
                            BarChartIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                            SheetTitle { class: "text-base font-bold truncate", "Results Breakdown" }
                        }
                        SheetDescription { class: "text-xs text-muted-foreground line-clamp-2",
                            "{title}"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                        aria_label: "Close results",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Option filter pills
                div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5 shrink-0",
                    button {
                        r#type: "button",
                        class: if active_opt.is_none() {
                            "px-3 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white whitespace-nowrap shrink-0 cursor-pointer"
                        } else {
                            "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground whitespace-nowrap shrink-0 transition cursor-pointer"
                        },
                        onclick: move |_| selected_option.set(None),
                        "All ({voters.len()})"
                    }
                    for opt in options.iter() {
                        {
                            let opt_id = opt.id.clone();
                            let is_active = active_opt.as_deref() == Some(opt_id.as_str());
                            let stat = if let Some(sats) = opt.sats {
                                format!("{} sats", format_sats_compact(sats))
                            } else {
                                format!("{}", opt.vote_count)
                            };
                            rsx! {
                                button {
                                    key: "pill-{opt.id}",
                                    r#type: "button",
                                    class: if is_active {
                                        "px-3 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white whitespace-nowrap shrink-0 cursor-pointer max-w-[14rem] truncate"
                                    } else {
                                        "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground whitespace-nowrap shrink-0 transition cursor-pointer max-w-[14rem] truncate"
                                    },
                                    onclick: move |_| selected_option.set(Some(opt_id.clone())),
                                    "{opt.label} · {stat}"
                                }
                            }
                        }
                    }
                }

                // Voter list (WoT-first)
                div { class: "flex-1 min-h-0 overflow-y-auto scrollbar-styled divide-y divide-border/50",
                    if filtered_voters.is_empty() {
                        div { class: "py-10 text-center text-sm text-muted-foreground",
                            "No verified voters for this option yet."
                        }
                    } else {
                        for voter in filtered_voters.iter().take(120) {
                            PollVoterRow {
                                key: "voter-{voter.pubkey_hex}-{voter.created_at}",
                                voter: voter.clone(),
                                option_labels: option_labels.clone(),
                                on_navigate: move |_| on_close.call(()),
                            }
                        }
                    }
                }

                // Tally integrity footer
                div { class: "pt-3 border-t border-border/60 flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground shrink-0",
                    div { class: "flex items-center gap-1.5",
                        ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                        if integrity.is_zap_poll {
                            span {
                                "{integrity.verified_votes} verified zap vote(s) · {integrity.unique_voters} voter(s)"
                            }
                        } else {
                            span {
                                "{integrity.unique_voters} unique voter(s) · {integrity.verified_votes} selection(s)"
                            }
                        }
                    }
                    div { class: "flex items-center gap-2",
                        if integrity.pending > 0 {
                            span { class: "text-amber-600 dark:text-amber-400",
                                "{integrity.pending} pending"
                            }
                        }
                        if integrity.rejected > 0 {
                            span { "{integrity.rejected} invalid filtered" }
                        }
                        if integrity.truncated {
                            span { class: "text-amber-600 dark:text-amber-400", "sample capped" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn PollVoterRow(
    voter: PollVoterEntry,
    option_labels: HashMap<String, String>,
    on_navigate: EventHandler<()>,
) -> Element {
    let meta = use_author_metadata(voter.pubkey_hex.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&voter.pubkey_hex));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    let time_ago = format_relative_time_or(voter.created_at, "now");

    rsx! {
        div { class: "py-2.5 flex items-center justify-between gap-3",
            Link {
                to: Route::AddressViewer {
                    address: profile_route_id(&voter.pubkey_hex),
                },
                onclick: move |_| on_navigate.call(()),
                class: "flex items-center gap-2.5 min-w-0 flex-1 group",
                UserAvatar {
                    picture: pic,
                    name: name.clone(),
                    class: "w-8 h-8 rounded-full shrink-0".to_string(),
                }
                div { class: "min-w-0 flex-1",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        span { class: "text-sm font-medium text-foreground group-hover:text-blue-500 truncate transition",
                            "{name}"
                        }
                        WotAuthorCue { author_pubkey: voter.pubkey_hex.clone() }
                    }
                    div { class: "flex items-center flex-wrap gap-1 mt-0.5",
                        for opt_id in voter.option_ids.iter() {
                            span {
                                key: "vopt-{opt_id}",
                                class: "px-1.5 py-0.5 rounded bg-muted text-[11px] text-muted-foreground max-w-[12rem] truncate",
                                "{option_labels.get(opt_id).cloned().unwrap_or_else(|| opt_id.clone())}"
                            }
                        }
                        span { class: "text-[11px] text-muted-foreground/70", "· {time_ago}" }
                    }
                }
            }
            if let Some(sats) = voter.sats {
                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-xs font-semibold shrink-0 tabular-nums",
                    ZapIcon { class: "w-3 h-3".to_string(), filled: true }
                    "{format_sats_compact(sats)}"
                }
            }
        }
    }
}
