//! Repository Discussions Page
//!
//! View NIP-23 (Kind 30023) & legacy (Kind 9805) discussions for a repository
//! inside `CodeRepoShell`.
use crate::components::code::{CodeAuthorRow, CodeRepoShell};
use crate::components::icons;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::discussions::fetch_repo_discussions;
use crate::services::git_hosting::fetch_repository;
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip34::{Discussion, Repository};
use dioxus::prelude::*;

#[derive(Clone, Copy, PartialEq)]
enum CategoryFilter {
    All,
    General,
    Ideas,
    QAndA,
    ShowAndTell,
}

impl CategoryFilter {
    fn label(&self) -> &'static str {
        match self {
            Self::All => "All",
            Self::General => "General",
            Self::Ideas => "Ideas",
            Self::QAndA => "Q&A",
            Self::ShowAndTell => "Show & Tell",
        }
    }
    fn matches(&self, discussion: &Discussion) -> bool {
        match self {
            Self::All => true,
            Self::General => discussion.category.as_deref() == Some("general"),
            Self::Ideas => discussion.category.as_deref() == Some("ideas"),
            Self::QAndA => discussion.category.as_deref() == Some("q-a"),
            Self::ShowAndTell => discussion.category.as_deref() == Some("show-and-tell"),
        }
    }
}

#[component]
pub fn CodeRepoDiscussions(naddr: String) -> Element {
    let mut discussions = use_signal(Vec::<Discussion>::new);
    let mut repo_opt = use_signal(|| None::<Repository>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut active_filter = use_signal(|| CategoryFilter::All);
    let mut reload_tick = use_signal(|| 0u32);
    let request_gen = use_stale_guard();
    let tick = *reload_tick.read();

    use_effect(use_reactive((&naddr, &tick), move |(n, _)| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = request_gen.bump();
        discussions.set(vec![]);
        loading.set(true);
        error.set(None);
        spawn(async move {
            let (repo_res, disc_res) =
                futures::join!(fetch_repository(&n), fetch_repo_discussions(&n));
            if request_gen.current() != generation {
                return;
            }
            if let Ok(r) = repo_res {
                repo_opt.set(Some(r));
            }
            match disc_res {
                Ok(fetched) => {
                    discussions.set(fetched);
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    let all_discussions = discussions.read();
    let filtered: Vec<_> = all_discussions
        .iter()
        .filter(|d| active_filter.read().matches(d))
        .cloned()
        .collect();
    let filters = [
        CategoryFilter::All,
        CategoryFilter::General,
        CategoryFilter::Ideas,
        CategoryFilter::QAndA,
        CategoryFilter::ShowAndTell,
    ];
    let is_owner = auth_store::get_pubkey()
        .zip(repo_opt.read().as_ref())
        .is_some_and(|(pk, r)| pk.eq_ignore_ascii_case(&r.pubkey));

    let subtitle = (!*loading.read())
        .then(|| format!("{} of {} discussions", filtered.len(), all_discussions.len()));

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Discussions".to_string(),
            subtitle,
            title_icon: Some(rsx! { icons::ChatBubbleIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("discussions".to_string()),
            is_owner,
            trailing: Some(rsx! {
                Link {
                    to: Route::CodeDiscussionNew {
                        naddr: naddr.clone(),
                    },
                    class: "px-3 py-1.5 text-xs font-semibold bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition inline-flex items-center gap-1",
                    icons::PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    "New Discussion"
                }
            }),
            max_width: "max-w-4xl".to_string(),

            div { class: "space-y-4",
                if !*loading.read() && !all_discussions.is_empty() {
                    div { class: "flex gap-2 flex-wrap",
                        for filter in filters.iter() {
                            button {
                                key: "{filter.label()}",
                                r#type: "button",
                                class: if *active_filter.read() == *filter {
                                    "px-3 py-1.5 text-xs rounded-full bg-primary text-primary-foreground font-semibold cursor-pointer"
                                } else {
                                    "px-3 py-1.5 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: {
                                    let f = *filter;
                                    move |_| active_filter.set(f)
                                },
                                "{filter.label()}"
                            }
                        }
                    }
                }

                if let Some(err) = error.read().as_ref() {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                    }
                } else if *loading.read() {
                    LoadingSkeleton {}
                } else if filtered.is_empty() {
                    if all_discussions.is_empty() {
                        EmptyDiscussions {}
                    } else {
                        div { class: "nb-orb-surface rounded-2xl border border-border/60 text-center py-12",
                            p { class: "text-muted-foreground text-sm", "No discussions matching this filter." }
                        }
                    }
                } else {
                    div { class: "rounded-2xl bg-card border border-border/60 divide-y divide-border/60 overflow-hidden",
                        for discussion in filtered.iter() {
                            DiscussionRow { key: "{discussion.event_id}", discussion: discussion.clone() }
                        }
                    }
                }
            }
        }
    }
}

fn discussion_preview_title(discussion: &Discussion) -> String {
    discussion
        .subject
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let mut chars = discussion.content.chars();
            let preview: String = chars.by_ref().take(80).collect();
            if chars.next().is_some() {
                format!("{preview}...")
            } else {
                preview
            }
        })
}

fn category_display_label(category: &str) -> &'static str {
    match category {
        "general" => "General",
        "ideas" => "Ideas",
        "q-a" => "Q&A",
        "show-and-tell" => "Show & Tell",
        _ => "Other",
    }
}

#[component]
fn DiscussionRow(discussion: Discussion) -> Element {
    let title = discussion_preview_title(&discussion);
    let category_label = discussion.category.as_deref().map(category_display_label);
    rsx! {
        Link {
            to: Route::CodeDiscussionDetail {
                note_id: discussion.event_id.clone(),
            },
            class: "block p-4 hover:bg-accent/40 transition",
            div { class: "flex items-start justify-between gap-3",
                div { class: "flex-1 min-w-0 space-y-1.5",
                    div { class: "flex items-center gap-2 min-w-0",
                        icons::ChatBubbleIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                        span { class: "font-medium text-sm text-foreground truncate", "{title}" }
                        if let Some(cat) = category_label {
                            span { class: "px-2 py-0.5 text-[11px] rounded-full bg-primary/10 text-primary border border-primary/20 shrink-0",
                                "{cat}"
                            }
                        }
                    }
                    CodeAuthorRow {
                        pubkey: discussion.pubkey.clone(),
                        timestamp: Some(discussion.created_at),
                        show_wot_cue: true,
                        avatar_class: "w-4 h-4".to_string(),
                        link_to_profile: false,
                    }
                }
                if discussion.comment_count > 0 {
                    div { class: "flex items-center gap-1 text-xs text-muted-foreground shrink-0 tabular-nums",
                        icons::ChatBubbleIcon { class: "w-3.5 h-3.5".to_string() }
                        "{discussion.comment_count}"
                    }
                }
            }
        }
    }
}

#[component]
fn EmptyDiscussions() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 text-center py-12 space-y-3",
            div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::ChatBubbleIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-base", "No Discussions Yet" }
            p { class: "text-muted-foreground text-sm", "Start a discussion to share ideas or ask questions." }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-2.5 animate-pulse",
            for i in 0..3 {
                div { key: "{i}", class: "rounded-2xl bg-card border border-border/60 p-4 space-y-2.5",
                    div { class: "h-4 bg-muted rounded w-2/3" }
                    div { class: "h-3 bg-muted rounded w-1/3" }
                }
            }
        }
    }
}
