//! Wiki Backlinks Component — NIP-54 `#w` backlinks across `kind 30818`
//! wiki pages and `kind 30041` publication sections.
use crate::components::icons::{ArrowLeftIcon, BookOpenIcon, Link2Icon};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::wiki_store::{fetch_wiki_backlink_items, WikiBacklinkItem};
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

/// Backlinks panel for wiki pages (fetches live `#w` backlinks across `30818` & `30041`).
#[component]
pub fn WikiBacklinks(
    identifier: String,
    #[props(default = None)] backlinks: Option<Vec<WikiBacklinkItem>>,
    #[props(default = String::new())] class: String,
    #[props(default = None)] on_count: Option<EventHandler<usize>>,
) -> Element {
    let mut loading = use_signal(|| backlinks.is_none());
    let mut items = use_signal(|| backlinks.clone().unwrap_or_default());
    let mut error = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    let has_preloaded = backlinks.is_some();
    use_effect(use_reactive(&identifier, move |id| {
        if has_preloaded {
            return;
        }
        let token = guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            match fetch_wiki_backlink_items(&id, 60).await {
                Ok(result) => {
                    if !guard.is_stale(token) {
                        if let Some(cb) = on_count {
                            cb.call(result.len());
                        }
                        items.set(result);
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(token) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    rsx! {
        div { class: "wiki-backlinks {class}",
            div { class: "flex items-center justify-between mb-3",
                h4 { class: "text-sm font-semibold text-foreground flex items-center gap-2",
                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    "Pages linking here"
                }
                if !items.read().is_empty() {
                    span { class: "text-xs text-muted-foreground", "{items.read().len()} references" }
                }
            }
            if *loading.read() {
                BacklinksSkeleton {}
            } else if let Some(ref e) = *error.read() {
                div { class: "text-sm text-destructive", "Failed to load backlinks: {e}" }
            } else if items.read().is_empty() {
                div { class: "text-sm text-muted-foreground py-4 text-center",
                    "No wiki pages or publication sections link to this topic yet."
                }
            } else {
                ul { class: "space-y-1.5",
                    for item in items.read().iter() {
                        BacklinkItem {
                            key: "{item.event.id.to_hex()}",
                            item: item.clone(),
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn BacklinkItem(item: WikiBacklinkItem) -> Element {
    let nav = use_navigator();
    let is_publication_section = item.kind == 30041;
    let target = if is_publication_section {
        Route::AddressViewer {
            address: item.naddr.clone(),
        }
    } else {
        let author_npub = item
            .event
            .pubkey
            .to_bech32()
            .unwrap_or_else(|_| item.author_pubkey.clone());
        Route::WikiDetail {
            npub: author_npub,
            identifier: item.identifier.clone(),
        }
    };

    rsx! {
        li { class: "group",
            button {
                r#type: "button",
                class: "w-full text-left p-2.5 rounded-xl hover:bg-accent transition-colors cursor-pointer",
                onclick: move |_| {
                    nav.push(target.clone());
                },
                div { class: "flex items-start gap-2.5",
                    div { class: "shrink-0 mt-0.5 text-muted-foreground group-hover:text-primary transition-colors",
                        if is_publication_section {
                            BookOpenIcon { class: "w-4 h-4".to_string() }
                        } else {
                            Link2Icon { class: "w-4 h-4".to_string() }
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "flex items-center gap-2 flex-wrap",
                            h5 { class: "text-sm font-medium text-foreground group-hover:text-primary transition-colors truncate",
                                "{item.title}"
                            }
                            span { class: "px-1.5 py-0.5 rounded-md text-[10px] font-medium bg-muted text-muted-foreground shrink-0",
                                if is_publication_section { "Publication" } else { "Wiki" }
                            }
                        }
                        if let Some(ref summary) = item.summary {
                            p { class: "text-xs text-muted-foreground line-clamp-2 mt-0.5",
                                "{summary}"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn BacklinksSkeleton() -> Element {
    rsx! {
        div { class: "space-y-2 animate-pulse",
            for i in 0..3 {
                div { key: "blsk-{i}", class: "flex items-start gap-2 p-2",
                    div { class: "w-4 h-4 bg-muted rounded" }
                    div { class: "flex-1 space-y-1.5",
                        div { class: "h-4 bg-muted rounded w-3/4" }
                        div { class: "h-3 bg-muted rounded w-full" }
                    }
                }
            }
        }
    }
}
