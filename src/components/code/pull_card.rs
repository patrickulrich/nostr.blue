//! Code Pull Request Card Component
//!
//! Displays NIP-34 Git patches (`1617`) and branch PRs (`1618`) in cards and rows.
use super::entry_card::CodeEntryCard;
use super::shell::CodeAuthorRow;
use super::status_badge::{status_color_class, StatusDisplayContext};
use crate::components::icons;
use crate::routes::Route;
use crate::utils::format::truncate_commit;
use crate::utils::nip34::PullRequest;
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use dioxus::prelude::*;
use nostr_sdk::prelude::Kind;

fn pr_kind(pr: &PullRequest) -> Kind {
    if pr.is_branch_pr() {
        Kind::GitPullRequest
    } else {
        Kind::GitPatch
    }
}

/// Pull request card component for lists
#[component]
pub fn CodePullCard(
    pr: PullRequest,
    #[props(default = false)] show_wot_cue: bool,
) -> Element {
    let footer_labels = pr.labels.clone();
    rsx! {
        CodeEntryCard {
            address: note_route_id_with_kind(&pr.event_id, Some(&pr.pubkey), Some(pr_kind(&pr))),
            event_id: Some(pr.event_id.clone()),
            status: pr.status,
            context: StatusDisplayContext::PullRequest,
            title: pr.display_title(),
            meta: rsx! {
                span { class: "font-mono", "#{pr.event_id_short()}" }
                span { "·" }
                CodeAuthorRow {
                    pubkey: pr.pubkey.clone(),
                    timestamp: Some(pr.created_at),
                    show_wot_cue,
                    avatar_class: "w-4 h-4".to_string(),
                }
                if let Some(ref branch) = pr.branch_name {
                    span { "·" }
                    code { class: "px-1.5 py-0.5 rounded bg-muted font-mono text-[11px] text-foreground/80",
                        "{branch}"
                    }
                }
                if let Some(ref commit) = pr.commit {
                    span { "·" }
                    span { class: "font-mono text-xs", "{truncate_commit(commit)}" }
                }
            },
            footer: Some(rsx! {
                div { class: "mt-2.5 flex items-center flex-wrap gap-1.5",
                    if pr.is_branch_pr() {
                        span { class: "px-2 py-0.5 text-xs rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20 font-medium",
                            "Branch PR"
                        }
                    } else if pr.is_cover_letter {
                        span { class: "px-2 py-0.5 text-xs rounded-full bg-purple-500/10 text-purple-600 dark:text-purple-400 border border-purple-500/20 font-medium",
                            "Cover Letter"
                        }
                    } else {
                        span { class: "px-2 py-0.5 text-xs rounded-full bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border border-emerald-500/20 font-medium",
                            "Patch"
                        }
                    }
                    for (idx , label) in footer_labels.iter().enumerate() {
                        span {
                            key: "{idx}_{label}",
                            class: "px-2 py-0.5 text-xs rounded-full bg-muted text-muted-foreground",
                            "{label}"
                        }
                    }
                }
            }),
        }
    }
}

/// Compact PR row for tables
#[component]
pub fn CodePullRow(pr: PullRequest) -> Element {
    let title = pr.display_title();
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: note_route_id_with_kind(&pr.event_id, Some(&pr.pubkey), Some(pr_kind(&pr))),
            },
            class: "flex items-center gap-3 px-3 py-2.5 hover:bg-accent/50 transition",
            icons::PullRequestIcon { class: format!("w-4 h-4 shrink-0 {}", status_color_class(pr.status)) }
            span { class: "flex-1 text-sm font-medium truncate text-foreground", "{title}" }
            if pr.is_branch_pr() {
                span { class: "text-[11px] font-medium px-1.5 py-0.5 rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 shrink-0",
                    "PR"
                }
            } else if pr.is_cover_letter {
                span { class: "text-[11px] font-medium px-1.5 py-0.5 rounded-full bg-purple-500/10 text-purple-600 dark:text-purple-400 shrink-0",
                    "CL"
                }
            }
            if let Some(ref commit) = pr.commit {
                span { class: "font-mono text-xs text-muted-foreground shrink-0", "{truncate_commit(commit)}" }
            }
        }
    }
}
