//! Berean Interlinear Word Study Panel + STEPBible Strong's Lexicon Sheet.
//!
//! Displays original Hebrew, Aramaic, and Greek words per verse (`bsb-interlinear`)
//! with transliteration, grammatical parsing, and Berean Standard Bible gloss.
//! Tapping any Strong's badge opens the STEPBible Lexicon sheet (`stepbible-lexicon`).
use crate::components::sheet::{SheetContent, SheetDescription, SheetHeader, SheetSide, SheetTitle};
use crate::components::Sheet;
use crate::hooks::use_stale_guard;
use crate::services::bible_api::{
    normalize_strongs_id, InterlinearChapterResponse, LexiconEntry,
};
use crate::stores::faith_store;
use dioxus::prelude::*;

#[component]
pub fn BibleInterlinearPanel(
    book: String,
    chapter: u32,
    #[props(default)] filter_verses: Vec<u32>,
) -> Element {
    let mut data: Signal<Option<Result<InterlinearChapterResponse, String>>> = use_signal(|| None);
    let mut loading = use_signal(|| false);
    let mut active_strongs: Signal<Option<(String, String)>> = use_signal(|| None); // (strongs, word_preview)
    let mut lexicon_entry: Signal<Option<Result<LexiconEntry, String>>> = use_signal(|| None);
    let mut loading_lexicon = use_signal(|| false);
    let stale = use_stale_guard();
    let lex_stale = use_stale_guard();

    use_effect(use_reactive((&book, &chapter), move |(b, ch)| {
        let stamp = stale.bump();
        loading.set(true);
        data.set(None);
        spawn(async move {
            let res = faith_store::load_interlinear_chapter(&b, ch).await;
            if stale.is_stale(stamp) {
                return;
            }
            data.set(Some(res));
            loading.set(false);
        });
    }));

    let mut open_lexicon = move |strongs: String, word: String| {
        let Some(normalized) = normalize_strongs_id(&strongs) else {
            return;
        };
        active_strongs.set(Some((normalized.clone(), word)));
        lexicon_entry.set(None);
        loading_lexicon.set(true);
        let stamp = lex_stale.bump();
        spawn(async move {
            let res = faith_store::load_lexicon_entry(&normalized).await;
            if lex_stale.is_stale(stamp) {
                return;
            }
            lexicon_entry.set(Some(res));
            loading_lexicon.set(false);
        });
    };

    let sheet_open = active_strongs.read().is_some();

    rsx! {
        div { class: "space-y-4",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                p { class: "text-xs text-muted-foreground",
                    "Original Hebrew, Aramaic & Greek words (Berean Interlinear). Tap any Strong's badge to open the STEPBible Lexicon."
                }
            }

            if *loading.read() {
                div { class: "space-y-4 animate-pulse",
                    for i in 0..4 {
                        div { key: "{i}", class: "h-24 bg-muted rounded-xl" }
                    }
                }
            } else {
                match &*data.read() {
                    None => rsx! {},
                    Some(Err(err)) => rsx! {
                        div { class: "text-center py-8 space-y-1",
                            p { class: "text-sm font-medium text-muted-foreground", "Interlinear data is unavailable for this chapter." }
                            p { class: "text-xs text-muted-foreground/80", "{err}" }
                        }
                    },
                    Some(Ok(resp)) => {
                        let verses: Vec<_> = resp
                            .chapter
                            .content
                            .iter()
                            .filter(|v| {
                                filter_verses.is_empty() || filter_verses.contains(&v.verse)
                            })
                            .collect();
                        rsx! {
                            div { class: "space-y-4",
                                for verse in verses {
                                    {
                                        let is_rtl = verse
                                            .words
                                            .first()
                                            .map(|w| w.language == "hebrew" || w.language == "aramaic")
                                            .unwrap_or(false);
                                        let lang_label = verse
                                            .words
                                            .first()
                                            .map(|w| match w.language.as_str() {
                                                "hebrew" => "Hebrew",
                                                "aramaic" => "Aramaic",
                                                "greek" => "Greek",
                                                other => other,
                                            })
                                            .unwrap_or("");
                                        rsx! {
                                            div {
                                                key: "il-{verse.verse}",
                                                class: "p-3.5 rounded-xl bg-card border border-border/70 space-y-2.5",
                                                div { class: "flex items-center justify-between",
                                                    span { class: "text-xs font-semibold uppercase tracking-wide text-amber-700 dark:text-amber-400",
                                                        "Verse {verse.verse}"
                                                    }
                                                    if !lang_label.is_empty() {
                                                        span { class: "text-[11px] px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                                                            "{lang_label}"
                                                        }
                                                    }
                                                }
                                                div {
                                                    dir: if is_rtl { "rtl" } else { "ltr" },
                                                    class: "flex flex-wrap gap-2",
                                                    for word in verse.words.iter() {
                                                        {
                                                            let strongs_opt = word
                                                                .strongs
                                                                .as_deref()
                                                                .and_then(normalize_strongs_id);
                                                            let text_preview = word.text.clone();
                                                            let title_attr = word
                                                                .parsing_full
                                                                .clone()
                                                                .or_else(|| word.parsing.clone())
                                                                .unwrap_or_default();
                                                            rsx! {
                                                                div {
                                                                    key: "w-{verse.verse}-{word.pos}",
                                                                    dir: "ltr",
                                                                    title: "{title_attr}",
                                                                    class: "px-2.5 py-2 rounded-lg bg-muted/40 border border-border/60 min-w-[5.5rem] flex flex-col items-center text-center gap-0.5",
                                                                    span {
                                                                        dir: if is_rtl { "rtl" } else { "ltr" },
                                                                        class: "text-base font-serif font-semibold text-foreground leading-snug",
                                                                        "{word.text}"
                                                                    }
                                                                    if let Some(ref translit) = word.transliteration {
                                                                        span { class: "text-[11px] italic text-muted-foreground", "{translit}" }
                                                                    }
                                                                    if let Some(ref gloss) = word.gloss {
                                                                        span { class: "text-xs font-medium text-foreground/90 mt-0.5", "{gloss}" }
                                                                    }
                                                                    div { class: "flex items-center gap-1 mt-1 flex-wrap justify-center",
                                                                        if let Some(strongs) = strongs_opt {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-800 dark:text-amber-300 hover:bg-amber-500/25 font-mono text-[10px] font-semibold transition",
                                                                                onclick: move |_| open_lexicon(strongs.clone(), text_preview.clone()),
                                                                                "{strongs}"
                                                                            }
                                                                        }
                                                                        if let Some(ref parse) = word.parsing {
                                                                            span { class: "text-[10px] font-mono text-muted-foreground", "{parse}" }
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
                                p { class: "text-[11px] text-muted-foreground pt-2 border-t border-border/60",
                                    "Berean Interlinear Bible (CC0) · STEPBible Lexicon (CC BY 4.0, Tyndale House, Cambridge)."
                                }
                            }
                        }
                    }
                }
            }

            Sheet {
                open: sheet_open,
                on_open_change: move |open: bool| {
                    if !open {
                        active_strongs.set(None);
                    }
                },
                SheetContent {
                    side: SheetSide::Right,
                    class: "w-full sm:max-w-md overflow-y-auto scrollbar-styled p-5".to_string(),
                    SheetHeader {
                        SheetTitle {
                            if let Some((ref code, ref preview)) = *active_strongs.read() {
                                "Strong's {code} · {preview}"
                            } else {
                                "Lexicon Entry"
                            }
                        }
                        SheetDescription {
                            "STEPBible Hebrew, Aramaic & Greek Lexicon (CC BY 4.0)"
                        }
                    }
                    div { class: "mt-4 space-y-4",
                        if *loading_lexicon.read() {
                            div { class: "space-y-3 animate-pulse",
                                div { class: "h-6 bg-muted rounded w-1/2" }
                                div { class: "h-24 bg-muted rounded" }
                                div { class: "h-16 bg-muted rounded" }
                            }
                        } else {
                            match &*lexicon_entry.read() {
                                None => rsx! {},
                                Some(Err(err)) => rsx! {
                                    div { class: "p-4 rounded-xl bg-destructive/10 text-destructive text-sm",
                                        "Could not load lexicon entry: {err}"
                                    }
                                },
                                Some(Ok(entry)) => rsx! {
                                    div { class: "space-y-4",
                                        div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                                            span { class: "px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-800 dark:text-amber-300 font-mono font-semibold",
                                                "{entry.id}"
                                            }
                                            span { class: "capitalize", "{entry.language}" }
                                            span { "· {entry.senses.len()} sense(s)" }
                                        }
                                        for sense in entry.senses.iter() {
                                            div {
                                                key: "{sense.id}",
                                                class: "p-3.5 rounded-xl bg-card border border-border space-y-2",
                                                div { class: "flex items-baseline justify-between gap-2 flex-wrap",
                                                    span { class: "text-xl font-serif font-bold text-foreground", "{sense.lemma}" }
                                                    if let Some(ref translit) = sense.transliteration {
                                                        span { class: "text-sm italic text-muted-foreground", "{translit}" }
                                                    }
                                                }
                                                div { class: "flex items-center gap-2 flex-wrap",
                                                    if let Some(ref gloss) = sense.gloss {
                                                        span { class: "text-sm font-semibold text-primary", "\"{gloss}\"" }
                                                    }
                                                    if let Some(ref pos) = sense.part_of_speech {
                                                        span { class: "text-[11px] font-mono px-1.5 py-0.5 rounded bg-muted text-muted-foreground", "{pos}" }
                                                    }
                                                }
                                                if !sense.definition.trim().is_empty() {
                                                    div { class: "text-sm text-foreground/85 leading-relaxed whitespace-pre-line pt-1",
                                                        "{sense.definition}"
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
}
