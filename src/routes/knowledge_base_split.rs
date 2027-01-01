//! Knowledge Base vertical (Articles, Wiki, Publications, Citations, Directories, NIPs)
//! route wrappers and coarse `wasm-split` boundary.
//!
//! All `/articles/*`, `/wiki/*`, `/publications/*`, `/citations/*`, `/nips/*`
//! routes and address viewers dispatch through a single `KB_LOADER` split module
//! (`module = "knowledge_base"`) so `nostrblue-knowledge-base` and its heavy
//! markup parsers stay out of first-visit `main.wasm`.

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::{Event as NostrEvent, Kind};
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::ToBech32;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static KB_CHUNK_INIT: Once = Once::new();

fn ensure_kb_chunk_initialized() {
    KB_CHUNK_INIT.call_once(|| {
        nostrblue_knowledge_base::init();
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_knowledge_base::routes::articles::home::reset_articles_feed_session();
            nostrblue_knowledge_base::stores::citation_store::clear_cache();
            nostrblue_knowledge_base::stores::wiki_store::clear_cache();
            nostrblue_knowledge_base::stores::publication_store::clear_cache();
            nostrblue_knowledge_base::stores::directory_store::clear_cache();
            nostrblue_knowledge_base::stores::embedding_store::clear_cache();
        });
    });
}

#[cfg(test)]
pub fn ensure_kb_chunk_initialized_for_test() {
    ensure_kb_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum KbChunkArgs {
    Articles,
    ArticleNew { edit: Option<String> },
    PublicationsHome,
    PublicationNew { edit: Option<String> },
    PublicationSearch { query: String },
    CitationsHome,
    NipsHome,
    NipNew { edit: Option<String> },
    NipDetail { nip_id: String },
    WikiHome,
    WikiNew {
        edit: Option<String>,
        fork: Option<String>,
        topic: Option<String>,
    },
    WikiDetail { npub: String, identifier: String },
    WikiSlug { slug: String, prefer: Option<String> },
    ArticleViewer { naddr: String },
    DirectoryViewer { naddr: String },
    CitationViewer { naddr: String },
    PublicationViewer { naddr: String },
    PublicationSectionViewer { naddr: String },
    WikiViewer {
        npub: String,
        identifier: String,
        naddr: Option<String>,
    },
    ArticleCard { event: Box<NostrEvent> },
    WikiCardFromEvent { event: Box<NostrEvent>, identifier: String },
    PublicationCardFromEvent { event: Box<NostrEvent>, naddr: String },
}

fn render_kb_chunk(args: KbChunkArgs) -> Element {
    ensure_kb_chunk_initialized();
    match args {
        KbChunkArgs::Articles => rsx! { nostrblue_knowledge_base::routes::articles::Articles {} },
        KbChunkArgs::ArticleNew { edit } => {
            let scope_key = format!("article-new::{}", edit.as_deref().unwrap_or(""));
            rsx! {
                for (scope_key, edit) in std::iter::once((scope_key, edit)) {
                    nostrblue_knowledge_base::routes::articles::ArticleNew {
                        key: "{scope_key}",
                        edit,
                    }
                }
            }
        }
        KbChunkArgs::PublicationsHome => {
            rsx! { nostrblue_knowledge_base::routes::articles::PublicationsHome {} }
        }
        KbChunkArgs::PublicationNew { edit } => {
            let scope_key = format!("publication-new::{}", edit.as_deref().unwrap_or(""));
            rsx! {
                for (scope_key, edit) in std::iter::once((scope_key, edit)) {
                    nostrblue_knowledge_base::routes::articles::PublicationNew {
                        key: "{scope_key}",
                        edit,
                    }
                }
            }
        }
        KbChunkArgs::PublicationSearch { query } => {
            rsx! { nostrblue_knowledge_base::routes::articles::PublicationSearch { query } }
        }
        KbChunkArgs::CitationsHome => {
            rsx! { nostrblue_knowledge_base::routes::citations::CitationsHome {} }
        }
        KbChunkArgs::NipsHome => rsx! { nostrblue_knowledge_base::routes::nips::NipsHome {} },
        KbChunkArgs::NipNew { edit } => {
            let scope_key = format!("nip-new::{}", edit.as_deref().unwrap_or(""));
            rsx! {
                for (scope_key, edit) in std::iter::once((scope_key, edit)) {
                    nostrblue_knowledge_base::routes::nips::NipNew {
                        key: "{scope_key}",
                        edit,
                    }
                }
            }
        }
        KbChunkArgs::NipDetail { nip_id } => {
            rsx! { nostrblue_knowledge_base::routes::nips::NipDetail { nip_id } }
        }
        KbChunkArgs::WikiHome => rsx! { nostrblue_knowledge_base::routes::wiki::WikiHome {} },
        KbChunkArgs::WikiNew { edit, fork, topic } => {
            let scope_key = format!(
                "wiki-new::{}::{}::{}",
                edit.as_deref().unwrap_or(""),
                fork.as_deref().unwrap_or(""),
                topic.as_deref().unwrap_or(""),
            );
            rsx! {
                for (scope_key, edit, fork, topic) in std::iter::once((scope_key, edit, fork, topic)) {
                    nostrblue_knowledge_base::routes::wiki::WikiNew {
                        key: "{scope_key}",
                        edit,
                        fork,
                        topic,
                    }
                }
            }
        }
        KbChunkArgs::WikiDetail { npub, identifier } => {
            rsx! { nostrblue_knowledge_base::routes::wiki::WikiDetail { npub, identifier } }
        }
        KbChunkArgs::WikiSlug { slug, prefer } => {
            rsx! { nostrblue_knowledge_base::routes::wiki::WikiSlug { slug, prefer } }
        }
        KbChunkArgs::ArticleViewer { naddr } => {
            rsx! { nostrblue_knowledge_base::components::viewers::article_viewer::ArticleViewer { naddr } }
        }
        KbChunkArgs::DirectoryViewer { naddr } => {
            rsx! { nostrblue_knowledge_base::components::viewers::directory_viewer::DirectoryViewer { naddr } }
        }
        KbChunkArgs::CitationViewer { naddr } => {
            rsx! { nostrblue_knowledge_base::components::viewers::citation_viewer::CitationViewer { naddr } }
        }
        KbChunkArgs::PublicationViewer { naddr } => {
            rsx! { nostrblue_knowledge_base::components::viewers::publication_viewer::PublicationViewer { naddr } }
        }
        KbChunkArgs::PublicationSectionViewer { naddr } => {
            rsx! { nostrblue_knowledge_base::components::viewers::publication_section_viewer::PublicationSectionViewer { naddr } }
        }
        KbChunkArgs::WikiViewer {
            npub,
            identifier,
            naddr,
        } => {
            rsx! { nostrblue_knowledge_base::components::viewers::wiki_viewer::WikiViewer { npub, identifier, naddr } }
        }
        KbChunkArgs::ArticleCard { event } => {
            rsx! { nostrblue_knowledge_base::components::article_card::ArticleCard { event: *event } }
        }
        KbChunkArgs::WikiCardFromEvent { event, identifier } => {
            if let Ok(article) = crate::utils::nip54::parse_wiki_article(&event) {
                let coord =
                    Coordinate::new(Kind::from(30818), event.pubkey).identifier(&article.identifier);
                let naddr = coord.to_bech32().unwrap_or_else(|_| identifier.clone());
                let a_tag = format!("30818:{}:{}", event.pubkey.to_hex(), article.identifier);
                let cached = nostrblue_knowledge_base::stores::wiki_store::CachedWikiPage {
                    event: *event,
                    forward_links: article.forward_links.clone(),
                    article,
                    naddr,
                    a_tag,
                    backward_links: vec![],
                    seen_on: vec![],
                };
                rsx! {
                    nostrblue_knowledge_base::components::wiki::card::WikiCardCompact { page: cached }
                }
            } else {
                let npub = event.pubkey.to_bech32().unwrap_or_else(|_| identifier.clone());
                rsx! {
                    Link {
                        to: crate::routes::Route::WikiDetail { npub, identifier },
                        class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                        "View Wiki Page"
                    }
                }
            }
        }
        KbChunkArgs::PublicationCardFromEvent { event, naddr } => {
            if let Some(publication) =
                nostrblue_knowledge_base::stores::publication_store::parse_publication_index(&event)
            {
                rsx! {
                    nostrblue_knowledge_base::components::publication::card::PublicationCardCompact {
                        publication,
                    }
                }
            } else {
                rsx! {
                    Link {
                        to: crate::routes::Route::PublicationDetail { naddr },
                        class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                        "View Publication"
                    }
                }
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static KB_LOADER: KbChunkArgs,
    module = "knowledge_base",
    entry = render_kb_chunk
);

#[component]
pub fn Articles() -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::Articles, label: "Articles".to_string() } }
}
#[component]
pub fn ArticleNew(#[props(default)] edit: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::ArticleNew { edit }, label: "Article Editor".to_string() } }
}
#[component]
pub fn PublicationsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::PublicationsHome, label: "Publications".to_string() } }
}
#[component]
pub fn PublicationNew(#[props(default)] edit: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::PublicationNew { edit }, label: "Publication Editor".to_string() } }
}
#[component]
pub fn PublicationSearch(query: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::PublicationSearch { query }, label: "Publication Search".to_string() } }
}
#[component]
pub fn CitationsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::CitationsHome, label: "Citations".to_string() } }
}
#[component]
pub fn NipsHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::NipsHome, label: "Protocol Specs".to_string() } }
}
#[component]
pub fn NipNew(#[props(default)] edit: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::NipNew { edit }, label: "New Spec".to_string() } }
}
#[component]
pub fn NipDetail(nip_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::NipDetail { nip_id }, label: "Protocol Spec".to_string() } }
}
#[component]
pub fn WikiHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::WikiHome, label: "Wiki".to_string() } }
}
#[component]
pub fn WikiNew(
    #[props(default)] edit: Option<String>,
    #[props(default)] fork: Option<String>,
    #[props(default)] topic: Option<String>,
) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::WikiNew { edit, fork, topic }, label: "Wiki Editor".to_string() } }
}
#[component]
pub fn WikiDetail(npub: String, identifier: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::WikiDetail { npub, identifier }, label: "Wiki Article".to_string() } }
}
#[component]
pub fn WikiSlug(slug: String, #[props(default)] prefer: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::WikiSlug { slug, prefer }, label: "Wiki".to_string() } }
}
#[component]
pub fn ArticleViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::ArticleViewer { naddr }, label: "Article".to_string() } }
}
#[component]
pub fn DirectoryViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::DirectoryViewer { naddr }, label: "Directory".to_string() } }
}
#[component]
pub fn CitationViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::CitationViewer { naddr }, label: "Citation".to_string() } }
}
#[component]
pub fn PublicationViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::PublicationViewer { naddr }, label: "Publication".to_string() } }
}
#[component]
pub fn PublicationSectionViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::PublicationSectionViewer { naddr }, label: "Publication Section".to_string() } }
}
#[component]
pub fn WikiViewerLazy(
    npub: String,
    identifier: String,
    #[props(default)] naddr: Option<String>,
) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::WikiViewer { npub, identifier, naddr }, label: "Wiki Article".to_string() } }
}
#[component]
pub fn ArticleCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::ArticleCard { event }, label: "Article".to_string(), compact: true } }
}
#[component]
pub fn WikiCardCompactLazy(event: Box<NostrEvent>, identifier: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::WikiCardFromEvent { event, identifier }, label: "Wiki Article".to_string(), compact: true } }
}
#[component]
pub fn PublicationCardCompactLazy(event: Box<NostrEvent>, naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: KB_LOADER, args: KbChunkArgs::PublicationCardFromEvent { event, naddr }, label: "Publication".to_string(), compact: true } }
}
