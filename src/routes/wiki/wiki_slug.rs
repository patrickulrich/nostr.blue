//! `/wiki/:slug`: an author's wiki pages when the slug is an `npub`, or a
//! topic's when it is an identifier.
use crate::components::icons::{ArrowLeftIcon, BookOpenIcon};
use crate::components::viewers::WikiAuthorViewer;
use crate::components::WikiCardSkeleton;
use crate::hooks::{NostrResourceState, use_nostr_resource_public_for};
use crate::routes::Route;
use crate::stores::{profiles, wiki_store};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

#[component]
pub fn WikiSlug(slug: String) -> Element {
    if slug.starts_with("npub1") {
        rsx! { WikiAuthorViewer { pubkey: slug } }
    } else {
        rsx! { WikiSlugTopic { topic: slug } }
    }
}

/// A topic's wiki pages, each under its author.
#[component]
fn WikiSlugTopic(topic: String) -> Element {
    let nav = use_navigator();
    let pages = use_nostr_resource_public_for(&topic, |topic: String| async move {
        wiki_store::fetch_wiki_pages_by_topic(&topic).await
    });
    let pages_state = pages.state();
    let author_count = match &*pages_state.read() {
        NostrResourceState::Loaded(pages) => pages.len(),
        _ => 0,
    };
    let go_back = move |_| {
        nav.push(Route::WikiHome {});
    };
    rsx! {
        div { class: "max-w-4xl mx-auto px-4 py-6",
            div { class: "mb-6",
                button {
                    class: "flex items-center gap-2 text-muted-foreground hover:text-foreground transition-colors",
                    onclick: go_back,
                    ArrowLeftIcon { class: "w-5 h-5" }
                    "Back to Wiki"
                }
            }
            h1 { class: "text-2xl font-bold text-foreground mb-2",
                "{topic}"
            }
            p { class: "text-muted-foreground mb-6",
                if author_count > 1 {
                    "{author_count} authors have written about this topic."
                } else if author_count == 1 {
                    "1 author has written about this topic."
                } else {
                    "No one has written about this topic yet."
                }
            }
            match &*pages_state.read() {
                NostrResourceState::Initializing | NostrResourceState::Loading => rsx! {
                    div { class: "space-y-4",
                        for _ in 0..3 {
                            WikiCardSkeleton {}
                        }
                    }
                },
                NostrResourceState::Error(e) => rsx! {
                    div { class: "p-4 rounded-lg bg-destructive/10 text-destructive mb-6",
                        "Error loading pages: {e}"
                    }
                },
                NostrResourceState::Loaded(pages) if pages.is_empty() => rsx! {
                    div { class: "flex flex-col items-center justify-center py-16 text-center",
                        BookOpenIcon { class: "w-16 h-16 text-muted-foreground mb-4" }
                        h2 { class: "text-xl font-semibold text-foreground mb-2", "No Pages Found" }
                        p { class: "text-muted-foreground mb-6 max-w-md",
                            "No wiki articles found for \"{topic}\"."
                        }
                        Link {
                            class: "flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition-colors",
                            to: Route::WikiNew {},
                            "Create \"{topic}\""
                        }
                    }
                },
                NostrResourceState::Loaded(pages) => rsx! {
                    div { class: "space-y-4",
                        for page in pages.iter() {
                            {
                                let page = page.clone();
                                let author_hex = page.event.pubkey.to_hex();
                                let author_profile = profiles::get_profile(&author_hex);
                                let author_name = author_profile
                                    .as_ref()
                                    .and_then(crate::stores::profiles::display_name_or_name)
                                    .unwrap_or_else(|| truncate_pubkey(&author_hex));
                                let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
                                let page_npub = page.event.pubkey.to_bech32().unwrap_or_else(|_| author_hex.clone());
                                let time_ago = crate::utils::time::format_relative_time_ex(page.event.created_at, true, true);
                                let page_identifier = page.article.identifier.clone();
                                rsx! {
                                    Link {
                                        to: Route::WikiDetail {
                                            npub: page_npub,
                                            identifier: page_identifier,
                                        },
                                        class: "block p-4 bg-card border border-border rounded-lg hover:border-primary/50 transition-colors",
                                        div { class: "flex items-start gap-4",
                                            if let Some(ref picture) = author_picture {
                                                img {
                                                    class: "w-10 h-10 rounded-full object-cover shrink-0",
                                                    src: "{picture}",
                                                    alt: "{author_name}",
                                                }
                                            } else {
                                                div { class: "w-10 h-10 rounded-full bg-gradient-to-br from-primary/50 to-accent/50 flex items-center justify-center text-sm font-medium text-primary-foreground shrink-0",
                                                    "{author_name.chars().next().unwrap_or('?').to_uppercase()}"
                                                }
                                            }
                                            div { class: "flex-1 min-w-0",
                                                h3 { class: "font-semibold text-lg text-foreground",
                                                    "{page.article.title}"
                                                }
                                                if let Some(ref summary) = page.article.summary {
                                                    p { class: "text-sm text-muted-foreground mt-1 line-clamp-2",
                                                        "{summary}"
                                                    }
                                                }
                                                div { class: "flex items-center gap-2 mt-2 text-sm text-muted-foreground",
                                                    span { "{author_name}" }
                                                    span { "•" }
                                                    span { "{time_ago}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                _ => rsx! {},
            }
        }
    }
}
