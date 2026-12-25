//! Publication Search Route (`/publications/search?:query`)
//!
//! Handles NKBIP-08 `book::` wikilinks (`?query=book::bible:genesis+2:4-9+|+kjv`),
//! legacy `?query=T=...&C=...&c=...&s=...&v=...` params, AND plain full-text queries,
//! returning BOTH kind `30040` books/chapters AND kind `30041` sections!
use crate::components::icons::{ArrowLeftIcon, BookOpenIcon, FileTextIcon, SearchIcon};
use crate::components::PublicationCardCompact;
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::publication_store::{self, PublicationSearchHit};
use crate::stores::nostr_client;
use crate::utils::nkbip08::{extract_book_reference_from_tags, extract_book_wikilinks, BookReference};
use dioxus::prelude::*;

/// Parse either `book::...` macro syntax OR legacy `T=&C=&c=&s=&v=` query params.
fn parse_query_to_reference(raw: &str) -> (Option<BookReference>, Option<String>) {
    let decoded_whole = urlencoding::decode(raw)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| raw.to_string());
    let trimmed = decoded_whole.trim();
    if trimmed.is_empty() {
        return (None, None);
    }

    // 1. Direct `book::...` or `[[book::...]]` syntax
    if let Some(bref) = extract_book_wikilinks(trimmed).into_iter().next() {
        return (Some(bref), None);
    }

    // 2. Legacy `T=...&C=...&c=...&s=...&v=...` structured params
    let mut title: Option<String> = None;
    let mut collection: Option<String> = None;
    let mut chapter: Option<String> = None;
    let mut sections: Vec<String> = Vec::new();
    let mut version: Option<String> = None;
    let mut matched_param = false;
    for pair in raw.split('&') {
        let mut parts = pair.splitn(2, '=');
        if let (Some(key), Some(value)) = (parts.next(), parts.next()) {
            let decoded = urlencoding::decode(value).unwrap_or_default().to_string();
            match key {
                "T" => {
                    title = Some(decoded);
                    matched_param = true;
                }
                "C" => {
                    collection = Some(decoded);
                    matched_param = true;
                }
                "c" => {
                    chapter = Some(decoded);
                    matched_param = true;
                }
                "s" => {
                    sections.push(decoded);
                    matched_param = true;
                }
                "v" => {
                    version = Some(decoded);
                    matched_param = true;
                }
                _ => {}
            }
        }
    }
    if matched_param
        && let Some(t) = title.filter(|s| !s.trim().is_empty())
    {
        let mut reference = BookReference::new(&t);
        if let Some(c) = collection {
            reference = reference.with_collection(&c);
        }
        if let Some(ch) = chapter {
            reference = reference.with_chapter(&ch);
        }
        for s in sections {
            reference = reference.with_section(&s);
        }
        if let Some(v) = version {
            reference = reference.with_version(&v);
        }
        return (Some(reference), None);
    }

    // 3. Plain text query fallback
    (None, Some(trimmed.to_string()))
}

#[component]
pub fn PublicationSearch(query: String) -> Element {
    let nav = use_navigator();
    let mut input_val = use_signal(|| {
        urlencoding::decode(&query)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| query.clone())
    });
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut hits = use_signal(Vec::<PublicationSearchHit>::new);
    let guard = use_stale_guard();

    let parsed = use_memo(use_reactive(&query, |q| parse_query_to_reference(&q)));
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();

    use_effect(use_reactive((&query, &client_init), move |(q, init)| {
        if !init {
            return;
        }
        let (bref, text_q) = parse_query_to_reference(&q);
        if bref.is_none() && text_q.is_none() {
            hits.set(Vec::new());
            loading.set(false);
            return;
        }
        let token = guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            match publication_store::search_publications_and_sections(
                text_q.as_deref(),
                bref.as_ref(),
                60,
            )
            .await
            {
                Ok(found) => {
                    if !guard.is_stale(token) {
                        hits.set(found);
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

    let submit_search = move |e: KeyboardEvent| {
        if e.key() == Key::Enter {
            let trimmed = input_val.read().trim().to_string();
            if !trimmed.is_empty() {
                nav.push(Route::PublicationSearch { query: trimmed });
            }
        }
    };

    let (book_ref, text_q) = parsed.read().clone();
    let results = hits.read().clone();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2.5",
                    Link {
                        to: Route::PublicationsHome {},
                        aria_label: "Back to Publications",
                        class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "relative flex-1 max-w-xl",
                        SearchIcon { class: "absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            class: "w-full h-9 pl-9 pr-4 rounded-full bg-muted/60 border border-border/60 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "book::bible:genesis 2:4-9 | kjv or search text…",
                            value: "{input_val}",
                            oninput: move |e| input_val.set(e.value()),
                            onkeydown: submit_search,
                        }
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-4 py-6 space-y-5",
                if let Some(ref bref) = book_ref {
                    div { class: "rounded-2xl bg-card border border-border/60 p-4 space-y-1.5",
                        div { class: "flex items-center gap-2 text-sm",
                            BookOpenIcon { class: "w-4.5 h-4.5 text-primary shrink-0".to_string() }
                            span { class: "font-semibold text-foreground", "{bref.display_text()}" }
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-primary/10 text-primary",
                                "NKBIP-08"
                            }
                        }
                        code { class: "inline-block text-xs font-mono text-muted-foreground bg-muted/60 px-2 py-0.5 rounded",
                            "{bref.raw}"
                        }
                    }
                } else if let Some(ref q) = text_q {
                    div { class: "text-sm text-muted-foreground",
                        "Searching books & sections for "
                        span { class: "font-semibold text-foreground", "“{q}”" }
                    }
                }

                if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl p-4 bg-destructive/10 border border-destructive/25 text-sm text-destructive",
                        "{err}"
                    }
                } else if *loading.read() {
                    div { class: "space-y-3",
                        for i in 0..5 {
                            div { key: "sr-skel-{i}", class: "h-24 rounded-2xl bg-muted/50 animate-pulse" }
                        }
                    }
                } else if results.is_empty() {
                    div { class: "py-16 text-center space-y-3 rounded-2xl border border-dashed border-border",
                        SearchIcon { class: "w-11 h-11 text-muted-foreground/60 mx-auto".to_string() }
                        h2 { class: "text-lg font-semibold text-foreground", "No Matches Found" }
                        p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                            "No NKBIP-01 publications (kind 30040) or sections (kind 30041) matched this query on connected or knowledge-base relays."
                        }
                    }
                } else {
                    div { class: "space-y-3",
                        p { class: "text-xs text-muted-foreground",
                            "{results.len()} matching book(s) and section(s)"
                        }
                        for hit in results.iter() {
                            match hit {
                                PublicationSearchHit::Publication(pub_idx) => rsx! {
                                    div { key: "pub-{pub_idx.a_tag}",
                                        PublicationCardCompact { publication: (**pub_idx).clone() }
                                    }
                                },
                                PublicationSearchHit::Section(sec) => {
                                    let snippet: String = sec.content.trim().chars().take(180).collect();
                                    let tags_vec: Vec<_> = sec.event.tags.iter().cloned().collect();
                                    let indexed_ref = extract_book_reference_from_tags(&tags_vec);
                                    rsx! {
                                        Link {
                                            key: "sec-{sec.a_tag}",
                                            to: Route::AddressViewer { address: sec.naddr.clone() },
                                            class: "block p-4 rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition space-y-1.5",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                    FileTextIcon { class: "w-3 h-3".to_string() }
                                                    "Section · 30041"
                                                }
                                                if let Some(ref ir) = indexed_ref {
                                                    span { class: "text-xs text-primary font-medium",
                                                        "{ir.display_text()}"
                                                    }
                                                }
                                            }
                                            h3 { class: "nb-font-editorial text-base font-bold text-foreground",
                                                "{sec.title}"
                                            }
                                            if !snippet.is_empty() {
                                                p { class: "text-xs sm:text-sm text-muted-foreground line-clamp-2",
                                                    "{snippet}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
