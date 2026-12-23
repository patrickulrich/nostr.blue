//! Code Repository Card Component
//!
//! Displays a NIP-34 repository card for lists and discovery pages with
//! `UserAvatar` + `format_npub_short`, optional `WotAuthorCue`, and `NoteFollowReportBanner`.
use crate::components::code::CodeAuthorRow;
use crate::components::icons;
use crate::components::NoteFollowReportBanner;
use crate::routes::Route;
use crate::utils::nip34::Repository;
use dioxus::prelude::*;

/// Repository card component
#[component]
pub fn CodeRepoCard(
    repo: Repository,
    #[props(default = true)] show_description: bool,
    #[props(default = true)] show_stats: bool,
    #[props(default = false)] show_wot_cue: bool,
) -> Element {
    let display_name = repo.name.clone().unwrap_or_else(|| repo.id.clone());
    let description = repo.description.clone().unwrap_or_default();
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition overflow-hidden",
            NoteFollowReportBanner { event_id: repo.event_id.clone() }
            Link {
                to: Route::AddressViewer {
                    address: repo.naddr.clone(),
                },
                class: "block p-4 hover:bg-accent/30 transition",
                div { class: "flex items-start gap-3",
                    div { class: "w-10 h-10 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                        icons::BookClosedIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "flex-1 min-w-0 space-y-1",
                        div { class: "flex items-center gap-2 min-w-0",
                            h3 { class: "font-semibold text-foreground truncate", "{display_name}" }
                            if !repo.relays.is_empty() {
                                span { class: "hidden sm:inline-flex items-center px-1.5 py-0.5 rounded-full text-[10px] font-medium bg-muted text-muted-foreground shrink-0",
                                    "{repo.relays.len()} relay(s)"
                                }
                            }
                        }
                        CodeAuthorRow {
                            pubkey: repo.pubkey.clone(),
                            timestamp: Some(repo.created_at),
                            show_wot_cue,
                        }
                    }
                }
                if show_description && !description.is_empty() {
                    p { class: "mt-2.5 text-sm text-muted-foreground line-clamp-2", "{description}" }
                }
                if !repo.topics.is_empty() {
                    div { class: "mt-2.5 flex flex-wrap gap-1.5",
                        for topic in repo.topics.iter().take(6) {
                            span {
                                key: "{topic}",
                                class: "px-2 py-0.5 rounded-full bg-primary/10 text-primary text-xs font-medium",
                                "#{topic}"
                            }
                        }
                    }
                }
                if show_stats {
                    div { class: "mt-3 flex items-center gap-4 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-1 tabular-nums",
                            icons::StarIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "{repo.star_count}" }
                        }
                        div { class: "flex items-center gap-1 tabular-nums",
                            icons::IssueIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "{repo.issue_count}" }
                        }
                        if repo.pr_count > 0 {
                            div { class: "flex items-center gap-1 tabular-nums",
                                icons::PullRequestIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "{repo.pr_count}" }
                            }
                        }
                        if !repo.clone.is_empty() {
                            div { class: "flex items-center gap-1",
                                icons::GitBranchIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Git" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Compact repository card for inline display
#[component]
pub fn CodeRepoCardCompact(repo: Repository) -> Element {
    let display_name = repo.name.clone().unwrap_or_else(|| repo.id.clone());
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: repo.naddr.clone(),
            },
            class: "flex items-center gap-2.5 p-2 rounded-xl hover:bg-accent/50 transition",
            div { class: "w-8 h-8 rounded-lg bg-primary/10 text-primary flex items-center justify-center shrink-0",
                icons::BookClosedIcon { class: "w-4 h-4".to_string() }
            }
            span { class: "font-medium text-sm truncate", "{display_name}" }
        }
    }
}
