//! Bounty Marketplace
//!
//! Browse all folded NIP-34 bounties (Kind 9806) across repositories inside
//! `CodeHubShell` with `WotTogglePill`, `CodeAuthorRow` + `WotAuthorCue`,
//! `NoteFollowReportBanner`, and mute/block filtering.
use nostrblue_protocol::CompactSortExt;
use crate::components::code::{CodeAuthorRow, CodeHubShell, CodeHubTab};
use crate::components::{icons, NoteFollowReportBanner};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::routes::Route;
use crate::services::git_hosting::bounties::fetch_all_bounties as fetch_folded_bounties;
use crate::services::git_hosting::relay_routing::fetch_code_events_with_db_merge;
use crate::stores::nostr_client::{self, FetchProfile};
use crate::stores::social::wot_store;
use crate::utils::format::format_sats_with_separator;
use crate::utils::nip34::{decode_naddr, Bounty, BountyStatus, Issue};
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::HashMap;

type Result<T, E = String> = std::result::Result<T, E>;

#[derive(Clone, Copy, PartialEq)]
enum BountySort {
    Newest,
    HighestReward,
    LowestReward,
}

#[derive(Clone, Copy, PartialEq)]
enum StatusFilter {
    All,
    Pending,
    Claimed,
    Paid,
}

#[derive(Debug, Clone, PartialEq)]
struct BountyListing {
    pub bounty: Bounty,
    pub issue_title: Option<String>,
    pub repo_name: Option<String>,
}

async fn fetch_all_bounties() -> Result<Vec<BountyListing>, String> {
    let bounties = fetch_folded_bounties(200).await?;

    let issue_ids: Vec<EventId> = bounties
        .iter()
        .filter_map(|b| EventId::from_hex(&b.issue_event_id).ok())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();

    let mut issue_map: HashMap<EventId, Issue> = HashMap::new();
    if !issue_ids.is_empty() {
        let issue_filter = Filter::new().ids(issue_ids).kind(Kind::GitIssue);
        if let Ok(issue_events) =
            fetch_code_events_with_db_merge(issue_filter, &[], FetchProfile::Ui).await
        {
            for event in &issue_events {
                if let Some(issue) = Issue::from_event(event)
                    && let Ok(eid) = EventId::from_hex(&issue.event_id)
                {
                    issue_map.insert(eid, issue);
                }
            }
        }
    }

    let mut listings = Vec::new();
    for bounty in bounties {
        let issue = EventId::from_hex(&bounty.issue_event_id)
            .ok()
            .and_then(|eid| issue_map.get(&eid));
        let issue_title = issue.and_then(|i| i.subject.clone());
        let repo_name = issue.and_then(|i| {
            if i.repository_naddr.is_empty() {
                None
            } else {
                decode_naddr(&i.repository_naddr)
                    .ok()
                    .map(|coord| coord.identifier.clone())
            }
        });
        listings.push(BountyListing {
            bounty,
            issue_title,
            repo_name,
        });
    }
    listings.sort_compact_by_key(|b| std::cmp::Reverse(b.bounty.created_at));
    Ok(listings)
}

#[component]
pub fn CodeBounties() -> Element {
    let mut bounties = use_signal(Vec::<BountyListing>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut sort = use_signal(|| BountySort::Newest);
    let mut status_filter = use_signal(|| StatusFilter::All);
    let mut min_amount = use_signal(|| 0u64);
    let mut search_query = use_signal(String::new);
    let mut wot_only = use_signal(|| false);
    let mut reload_tick = use_signal(|| 0u32);
    let (_, cached_blocked_users, _) = use_mute_block_cache();

    let stale_gen = use_stale_guard();
    use_effect(use_reactive(&reload_tick, move |_tick| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let current_gen = stale_gen.bump();
        error.set(None);
        loading.set(true);
        spawn(async move {
            match fetch_all_bounties().await {
                Ok(b) => {
                    if stale_gen.current() == current_gen {
                        bounties.set(b);
                    }
                }
                Err(e) => {
                    if stale_gen.current() == current_gen {
                        error.set(Some(e));
                    }
                }
            }
            if stale_gen.current() == current_gen {
                loading.set(false);
            }
        });
    }));

    let query = search_query.read().trim().to_lowercase();
    let current_sort = *sort.read();
    let current_status = *status_filter.read();
    let current_min = *min_amount.read();
    let wot_active = *wot_only.read();
    let blocked = cached_blocked_users.read().clone();

    let mut sorted_bounties: Vec<BountyListing> = bounties
        .read()
        .iter()
        .filter(|l| {
            if let Some(ref set) = blocked
                && set.contains(&l.bounty.pubkey)
            {
                return false;
            }
            !(wot_active
                && wot_store::is_wot_active()
                && !wot_store::is_known_or_trusted(&l.bounty.pubkey))
        })
        .filter(|l| match current_status {
            StatusFilter::All => true,
            StatusFilter::Pending => l.bounty.status == BountyStatus::Pending,
            StatusFilter::Claimed => l.bounty.status == BountyStatus::Claimed,
            StatusFilter::Paid => l.bounty.status == BountyStatus::Paid,
        })
        .filter(|l| l.bounty.amount_sats >= current_min)
        .filter(|l| {
            if query.is_empty() {
                return true;
            }
            let title_match = l
                .issue_title
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains(&query);
            let repo_match = l
                .repo_name
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains(&query);
            let pubkey_match = l.bounty.pubkey.to_lowercase().contains(&query);
            title_match || repo_match || pubkey_match
        })
        .cloned()
        .collect();

    match current_sort {
        BountySort::Newest => {
            sorted_bounties.sort_compact_by_key(|b| std::cmp::Reverse(b.bounty.created_at))
        }
        BountySort::HighestReward => {
            sorted_bounties.sort_compact_by_key(|b| std::cmp::Reverse(b.bounty.amount_sats))
        }
        BountySort::LowestReward => sorted_bounties.sort_compact_by_key(|a| a.bounty.amount_sats),
    }

    let bounties_snapshot = bounties.read();
    let total_count = bounties_snapshot.len();
    let total_sats: u64 = bounties_snapshot
        .iter()
        .fold(0u64, |acc, l| acc.saturating_add(l.bounty.amount_sats));
    let pending_count = bounties_snapshot
        .iter()
        .filter(|l| l.bounty.status == BountyStatus::Pending)
        .count();
    drop(bounties_snapshot);

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Bounties,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            on_search_change: Some(EventHandler::new(move |val: String| search_query.set(val))),
            max_width: "max-w-5xl".to_string(),
            div { class: "space-y-5",
                // Stats strip
                if !*loading.read() && error.read().is_none() {
                    div { class: "grid grid-cols-3 gap-3",
                        StatCard { label: "Total Bounties", value: total_count.to_string() }
                        StatCard { label: "Open Bounties", value: pending_count.to_string() }
                        StatCard { label: "Total Sats", value: format_sats_with_separator(total_sats) }
                    }
                }

                // Filter controls
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-3.5 space-y-3",
                    div { class: "flex flex-wrap items-center gap-2 justify-between",
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                            StatusChip {
                                label: "All",
                                active: current_status == StatusFilter::All,
                                onclick: move |_| status_filter.set(StatusFilter::All),
                            }
                            StatusChip {
                                label: "Pending",
                                active: current_status == StatusFilter::Pending,
                                onclick: move |_| status_filter.set(StatusFilter::Pending),
                            }
                            StatusChip {
                                label: "Claimed",
                                active: current_status == StatusFilter::Claimed,
                                onclick: move |_| status_filter.set(StatusFilter::Claimed),
                            }
                            StatusChip {
                                label: "Paid",
                                active: current_status == StatusFilter::Paid,
                                onclick: move |_| status_filter.set(StatusFilter::Paid),
                            }
                        }
                        div { class: "flex items-center gap-3 text-xs",
                            span { class: "text-muted-foreground", "Sort:" }
                            SortButton {
                                label: "Newest",
                                active: current_sort == BountySort::Newest,
                                onclick: move |_| sort.set(BountySort::Newest),
                            }
                            SortButton {
                                label: "Highest",
                                active: current_sort == BountySort::HighestReward,
                                onclick: move |_| sort.set(BountySort::HighestReward),
                            }
                            SortButton {
                                label: "Lowest",
                                active: current_sort == BountySort::LowestReward,
                                onclick: move |_| sort.set(BountySort::LowestReward),
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 text-xs",
                        span { class: "text-muted-foreground", "Min reward:" }
                        input {
                            class: "w-28 px-2.5 py-1 bg-muted rounded-lg text-xs font-mono focus:outline-hidden focus:ring-1 focus:ring-primary",
                            r#type: "number",
                            placeholder: "0",
                            aria_label: "Minimum bounty amount in sats",
                            value: "{*min_amount.read()}",
                            oninput: move |e| min_amount.set(e.value().parse::<u64>().unwrap_or(0)),
                        }
                        span { class: "text-muted-foreground", "sats" }
                    }
                }

                if *loading.read() {
                    LoadingSkeleton {}
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        icons::XCircleIcon { class: "w-8 h-8 text-destructive mx-auto".to_string() }
                        h3 { class: "font-semibold text-base", "Failed to load bounties" }
                        p { class: "text-muted-foreground text-sm", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                    }
                } else if sorted_bounties.is_empty() {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                        icons::BoltIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                        h3 { class: "font-semibold text-base", "No bounties found" }
                        p { class: "text-muted-foreground text-sm",
                            if total_count > 0 {
                                "Try adjusting your filters or turning off WoT filtering."
                            } else {
                                "No bounties have been posted yet. Open any repository issue to attach a Lightning bounty."
                            }
                        }
                        if wot_active && total_count > 0 {
                            button {
                                r#type: "button",
                                class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| wot_only.set(false),
                                "Show all"
                            }
                        }
                    }
                } else {
                    p { class: "text-xs font-medium text-muted-foreground",
                        "{sorted_bounties.len()} bounty(s)"
                    }
                    div { class: "space-y-2.5",
                        for listing in sorted_bounties.iter() {
                            BountyCard { key: "{listing.bounty.root_event_id}", listing: listing.clone() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn BountyCard(listing: BountyListing) -> Element {
    let bounty = &listing.bounty;
    let status_class = match bounty.status {
        BountyStatus::Pending => "bg-amber-500/15 text-amber-700 dark:text-amber-400",
        BountyStatus::Claimed => "bg-blue-500/15 text-blue-700 dark:text-blue-400",
        BountyStatus::Paying => "bg-purple-500/15 text-purple-700 dark:text-purple-400",
        BountyStatus::Paid => "bg-emerald-500/15 text-emerald-700 dark:text-emerald-400",
        BountyStatus::Cancelled => "bg-muted text-muted-foreground",
    };
    let amount_display = format_sats_with_separator(bounty.amount_sats);
    let issue_address = note_route_id_with_kind(
        &bounty.issue_event_id,
        None,
        Some(nostr_sdk::prelude::Kind::GitIssue),
    );

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition overflow-hidden",
            NoteFollowReportBanner { event_id: bounty.root_event_id.clone() }
            Link {
                to: Route::AddressViewer { address: issue_address },
                class: "block p-4 hover:bg-accent/30 transition space-y-2",
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-400 text-xs font-semibold tabular-nums",
                        icons::BoltIcon { class: "w-3.5 h-3.5".to_string() }
                        "{amount_display} sats"
                    }
                    span { class: "px-2 py-0.5 rounded-full text-xs font-medium {status_class}",
                        "{bounty.status.label()}"
                    }
                    if let Some(ref repo) = listing.repo_name {
                        span { class: "inline-flex items-center gap-1 text-xs text-muted-foreground ml-auto",
                            icons::GitBranchIcon { class: "w-3 h-3".to_string() }
                            "{repo}"
                        }
                    }
                }
                div { class: "text-sm font-semibold text-foreground",
                    if let Some(ref title) = listing.issue_title {
                        "{title}"
                    } else {
                        span { class: "text-muted-foreground font-mono text-xs",
                            "Issue #{bounty.issue_event_id.chars().take(8).collect::<String>()}"
                        }
                    }
                }
                CodeAuthorRow {
                    pubkey: bounty.pubkey.clone(),
                    timestamp: Some(bounty.created_at),
                    show_wot_cue: true,
                    avatar_class: "w-4 h-4".to_string(),
                }
            }
        }
    }
}

#[component]
fn SortButton(label: &'static str, active: bool, onclick: EventHandler<MouseEvent>) -> Element {
    let class = if active {
        "text-primary font-semibold cursor-pointer"
    } else {
        "text-muted-foreground hover:text-foreground cursor-pointer"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{class}",
            aria_pressed: if active { "true" } else { "false" },
            onclick: move |e| onclick.call(e),
            "{label}"
        }
    }
}

#[component]
fn StatusChip(label: &'static str, active: bool, onclick: EventHandler<MouseEvent>) -> Element {
    let class = if active {
        "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
    } else {
        "px-3 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:bg-accent cursor-pointer"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{class}",
            aria_pressed: if active { "true" } else { "false" },
            onclick: move |e| onclick.call(e),
            "{label}"
        }
    }
}

#[component]
fn StatCard(label: &'static str, value: String) -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-3.5 text-center",
            div { class: "text-lg font-bold text-foreground tabular-nums", "{value}" }
            div { class: "text-xs text-muted-foreground", "{label}" }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-3 animate-pulse",
            div { class: "grid grid-cols-3 gap-3",
                for i in 0..3 {
                    div { key: "stat-{i}", class: "rounded-2xl bg-card border border-border/60 p-3.5",
                        div { class: "h-6 bg-muted rounded w-1/2 mx-auto mb-1" }
                        div { class: "h-3 bg-muted rounded w-2/3 mx-auto" }
                    }
                }
            }
            for i in 0..4 {
                div { key: "card-{i}", class: "p-4 rounded-2xl bg-card border border-border/60",
                    div { class: "flex items-center gap-2 mb-2",
                        div { class: "h-5 bg-muted rounded-full w-24" }
                        div { class: "h-4 bg-muted rounded-full w-16" }
                    }
                    div { class: "h-4 bg-muted rounded w-2/3 mb-2" }
                    div { class: "h-3 bg-muted rounded w-1/3" }
                }
            }
        }
    }
}
