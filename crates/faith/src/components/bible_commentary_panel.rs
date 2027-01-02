//! Bible Commentary Panel — dynamically loads all 26 commentaries from
//! Free Use Bible API with stale-guarded fetching and optional verse filter.
use crate::hooks::use_stale_guard;
use crate::services::bible_api::{fetch_commentary_chapter, CommentaryChapterResponse};
use crate::stores::faith_store::{self, AVAILABLE_COMMENTARIES};
use dioxus::prelude::*;

const DEFAULT_COMMENTARY: &str = "tyndale";

#[component]
pub fn BibleCommentaryPanel(
    translation: String,
    book: String,
    chapter: u32,
    #[props(default)] filter_verses: Vec<u32>,
) -> Element {
    let mut selected_commentary = use_signal(|| DEFAULT_COMMENTARY.to_string());
    let mut commentary_data: Signal<Option<Result<CommentaryChapterResponse, String>>> =
        use_signal(|| None);
    let mut loading = use_signal(|| false);
    let mut show_intro = use_signal(|| true);
    let stale = use_stale_guard();
    let _ = &translation;

    // Fetch full 26-commentary catalog once.
    use_effect(move || {
        if AVAILABLE_COMMENTARIES.peek().is_empty() {
            spawn(async move {
                let _ = faith_store::ensure_commentaries_catalog().await;
            });
        }
    });

    let cid_track = selected_commentary.read().clone();
    use_effect(use_reactive(
        (&cid_track, &book, &chapter),
        move |(cid, b, ch)| {
            let stamp = stale.bump();
            loading.set(true);
            commentary_data.set(None);
            spawn(async move {
                let result = fetch_commentary_chapter(&cid, &b, ch).await;
                if stale.is_stale(stamp) {
                    return;
                }
                commentary_data.set(Some(result));
                loading.set(false);
            });
        },
    ));

    let catalog = AVAILABLE_COMMENTARIES.read().clone();
    let active_meta = catalog
        .iter()
        .find(|c| c.id == *selected_commentary.read())
        .cloned();

    rsx! {
        div { class: "space-y-4",
            div { class: "flex flex-col sm:flex-row sm:items-center gap-2",
                select {
                    class: "flex-1 px-3 py-2 bg-background border border-border rounded-lg text-sm font-medium",
                    aria_label: "Select Bible commentary",
                    value: "{selected_commentary}",
                    onchange: move |evt| selected_commentary.set(evt.value()),
                    if catalog.is_empty() {
                        option { value: "tyndale", "Tyndale Open Study Notes" }
                        option { value: "matthew-henry", "Matthew Henry" }
                        option { value: "adam-clarke", "Adam Clarke" }
                        option { value: "jamieson-fausset-brown", "Jamieson-Fausset-Brown" }
                        option { value: "john-gill", "John Gill" }
                        option { value: "keil-delitzsch", "Keil & Delitzsch (OT)" }
                    } else {
                        for comm in catalog.iter() {
                            option {
                                key: "{comm.id}",
                                value: "{comm.id}",
                                if comm.language != "eng" && !comm.language.is_empty() {
                                    "{comm.english_name} ({comm.language})"
                                } else {
                                    "{comm.english_name}"
                                }
                            }
                        }
                    }
                }
                if !catalog.is_empty() {
                    span { class: "text-xs text-muted-foreground shrink-0",
                        "{catalog.len()} commentaries"
                    }
                }
            }

            if !filter_verses.is_empty() {
                p { class: "text-xs text-primary font-medium",
                    "Filtering to selected verse(s)"
                }
            }

            if *loading.read() {
                div { class: "space-y-4 animate-pulse",
                    for i in 0..5 {
                        div {
                            key: "{i}",
                            class: "h-20 bg-muted rounded-lg",
                        }
                    }
                }
            } else {
                match &*commentary_data.read() {
                    None => rsx! {
                        div { class: "text-center py-8 text-muted-foreground text-sm",
                            "Select a commentary to study this chapter"
                        }
                    },
                    Some(Err(err)) => rsx! {
                        div { class: "text-center py-8 space-y-2",
                            p { class: "text-sm font-medium text-muted-foreground",
                                "This commentary does not cover this book or chapter."
                            }
                            p { class: "text-xs text-muted-foreground/80", "{err}" }
                        }
                    },
                    Some(Ok(data)) => {
                        let intro = data.chapter.introduction.clone().filter(|s| !s.trim().is_empty());
                        let verses: Vec<_> = data
                            .chapter
                            .content
                            .iter()
                            .filter(|v| {
                                !v.content.is_empty()
                                    && (filter_verses.is_empty()
                                        || filter_verses.contains(&v.number))
                            })
                            .collect();
                        rsx! {
                            div { class: "space-y-4",
                                if let Some(intro_text) = intro {
                                    div { class: "bg-muted/35 border border-border/60 rounded-xl overflow-hidden",
                                        button {
                                            r#type: "button",
                                            class: "w-full flex items-center justify-between px-4 py-3 text-left hover:bg-muted/50 transition",
                                            onclick: move |_| {
                                                let current = *show_intro.read();
                                                show_intro.set(!current);
                                            },
                                            span { class: "text-sm font-semibold", "Chapter Introduction" }
                                            span { class: "text-xs text-muted-foreground",
                                                if *show_intro.read() { "▼" } else { "▶" }
                                            }
                                        }
                                        if *show_intro.read() {
                                            div { class: "px-4 pb-4 text-sm text-muted-foreground leading-relaxed whitespace-pre-line",
                                                "{intro_text}"
                                            }
                                        }
                                    }
                                }

                                if verses.is_empty() {
                                    div { class: "text-center py-8 text-sm text-muted-foreground",
                                        "No commentary notes for the selected verse(s) in this commentary."
                                    }
                                } else {
                                    for verse in verses {
                                        div {
                                            key: "cv-{verse.number}",
                                            class: "p-3.5 rounded-xl bg-card border border-border/70 space-y-2",
                                            h4 { class: "text-xs font-semibold uppercase tracking-wide text-amber-700 dark:text-amber-400",
                                                "Verse {verse.number}"
                                            }
                                            for (idx, para) in verse.content.iter().enumerate() {
                                                p {
                                                    key: "cp-{verse.number}-{idx}",
                                                    class: "text-sm text-foreground/85 leading-relaxed",
                                                    "{para}"
                                                }
                                            }
                                        }
                                    }
                                }

                                if let Some(meta) = active_meta {
                                    div { class: "pt-3 border-t border-border/60 text-xs text-muted-foreground flex flex-wrap items-center gap-2",
                                        span { "Source: {meta.english_name}" }
                                        if let Some(ref notes) = meta.license_notes {
                                            span { "· {notes}" }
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
