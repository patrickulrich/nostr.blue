//! Code Issue Card Component
//!
//! Displays NIP-34 Git issues in cards and compact rows with `UserAvatar` & WoT cue.
use super::entry_card::CodeEntryCard;
use super::shell::CodeAuthorRow;
use super::status_badge::StatusDisplayContext;
use crate::components::icons::CommentIcon;
use crate::components::UserAvatar;
use crate::routes::Route;
use crate::utils::format::format_npub_short;
use crate::utils::nip34::Issue;
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use dioxus::prelude::*;
use nostr_sdk::prelude::Kind;

/// Issue card component for lists
#[component]
pub fn CodeIssueCard(
    issue: Issue,
    #[props(default = false)] show_wot_cue: bool,
) -> Element {
    let footer_labels = issue.labels.clone();
    let footer_assignees = issue.assignees.clone();
    rsx! {
        CodeEntryCard {
            address: note_route_id_with_kind(&issue.event_id, Some(&issue.pubkey), Some(Kind::GitIssue)),
            event_id: Some(issue.event_id.clone()),
            status: issue.status,
            context: StatusDisplayContext::Issue,
            title: issue.display_title(),
            meta: rsx! {
                span { class: "font-mono", "#{issue.event_id_short()}" }
                span { "·" }
                CodeAuthorRow {
                    pubkey: issue.pubkey.clone(),
                    timestamp: Some(issue.created_at),
                    show_wot_cue,
                    avatar_class: "w-4 h-4".to_string(),
                }
                if issue.comment_count > 0 {
                    span { "·" }
                    div { class: "flex items-center gap-1 tabular-nums",
                        CommentIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "{issue.comment_count}" }
                    }
                }
            },
            footer: (!footer_labels.is_empty() || !footer_assignees.is_empty()).then(|| rsx! {
                div { class: "mt-2.5 flex flex-wrap gap-1.5 items-center",
                    for label in footer_labels.iter() {
                        span {
                            key: "{label}",
                            class: "px-2 py-0.5 text-xs rounded-full bg-primary/10 text-primary border border-primary/20 font-medium",
                            "{label}"
                        }
                    }
                    if !footer_assignees.is_empty() {
                        div { class: format!("flex items-center -space-x-1{}", if !footer_labels.is_empty() { " ml-auto" } else { "" }),
                            for assignee in footer_assignees.iter() {
                                {
                                    let prof = crate::stores::profiles::get_cached_profile_tracked(assignee);
                                    let name = prof
                                        .as_ref()
                                        .and_then(|p| p.resolved_name())
                                        .unwrap_or_else(|| format_npub_short(assignee));
                                    rsx! {
                                        div { key: "{assignee}", title: "{name}",
                                            UserAvatar {
                                                picture: prof.as_ref().and_then(|p| p.picture.clone()),
                                                name: name.clone(),
                                                class: "w-5 h-5 rounded-full ring-2 ring-card shrink-0".to_string(),
                                                author_pubkey: Some(assignee.clone()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
        }
    }
}

/// Compact issue row for tables
#[component]
pub fn CodeIssueRow(issue: Issue) -> Element {
    let title = issue.display_title();
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: note_route_id_with_kind(&issue.event_id, Some(&issue.pubkey), Some(Kind::GitIssue)),
            },
            class: "flex items-center gap-3 px-3 py-2.5 hover:bg-accent/50 transition",
            div { class: format!("w-2.5 h-2.5 rounded-full shrink-0 {}", issue.status.bg_class()) }
            span { class: "flex-1 text-sm font-medium truncate text-foreground", "{title}" }
            if !issue.labels.is_empty() {
                div { class: "hidden sm:flex items-center gap-1 shrink-0",
                    for label in issue.labels.iter().take(2) {
                        span {
                            key: "{label}",
                            class: "px-2 py-0.5 text-[11px] rounded-full bg-muted text-muted-foreground",
                            "{label}"
                        }
                    }
                }
            }
            if issue.comment_count > 0 {
                div { class: "flex items-center gap-1 text-xs text-muted-foreground tabular-nums shrink-0",
                    CommentIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "{issue.comment_count}" }
                }
            }
        }
    }
}
