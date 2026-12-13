//! Code Repository Card Component
//!
//! Displays a repository card for lists and discovery pages.
use crate::routes::Route;
use crate::utils::nip34::Repository;
use dioxus::prelude::*;
/// Repository card component
#[component]
pub fn CodeRepoCard(
    repo: Repository,
    #[props(default = true)] show_description: bool,
    #[props(default = true)] show_stats: bool,
) -> Element {
    let display_name = repo.name.clone().unwrap_or_else(|| repo.id.clone());
    let description = repo.description.clone().unwrap_or_default();
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: repo.naddr.clone(),
            },
            class: "block p-4 border border-border rounded-lg hover:bg-accent/50 transition",
            div { class: "flex items-start gap-3",
                div { class: "w-10 h-10 rounded-lg bg-muted flex items-center justify-center shrink-0",
                    crate::components::icons::BookClosedIcon { class: "w-5 h-5 text-muted-foreground".to_string() }
                }
                div { class: "flex-1 min-w-0",
                    h3 { class: "font-semibold text-foreground truncate", "{display_name}" }
                    p { class: "text-sm text-muted-foreground truncate", "{repo.pubkey_display()}" }
                }
            }
            if show_description && !description.is_empty() {
                p { class: "mt-2 text-sm text-muted-foreground line-clamp-2", "{description}" }
            }
            if !repo.topics.is_empty() {
                div { class: "mt-2 flex flex-wrap gap-1",
                    for topic in repo.topics.iter() {
                        span {
                            key: "{topic}",
                            class: "px-2 py-0.5 rounded-full bg-accent text-accent-foreground text-xs",
                            "{topic}"
                        }
                    }
                }
            }
            if show_stats {
                div { class: "mt-3 flex items-center gap-4 text-sm text-muted-foreground",
                    div { class: "flex items-center gap-1",
                        crate::components::icons::StarIcon { class: "w-4 h-4".to_string() }
                        span { "{repo.star_count}" }
                    }
                    div { class: "flex items-center gap-1",
                        crate::components::icons::InfoCircleIcon { class: "w-4 h-4".to_string() }
                        span { "{repo.issue_count}" }
                    }
                    if !repo.clone.is_empty() {
                        div { class: "flex items-center gap-1",
                            crate::components::icons::GitBranchIcon { class: "w-4 h-4".to_string() }
                            span { "Clone" }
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
            class: "flex items-center gap-2 p-2 rounded-lg hover:bg-accent/50 transition",
            div { class: "w-8 h-8 rounded bg-muted flex items-center justify-center shrink-0",
                crate::components::icons::BookClosedIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
            }
            span { class: "font-medium truncate", "{display_name}" }
        }
    }
}
