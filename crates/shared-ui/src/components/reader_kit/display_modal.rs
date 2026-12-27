//! Editorial Reading Display Settings Modal (`Aa`) for long-form NIP-23 articles.
//!
//! Persists typography, reading measure, surface tint, drop-cap, and inline
//! highlight preferences across devices via NIP-78 `UserPrefsBlob` (`AppSettings.articles`).

use crate::components::icons::XMarkAlt2Icon;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::settings_store::{
    self, AppSettingsStoreExt, ArticleFontFamily, ArticleMeasure, ArticleReaderPrefs,
    ArticleSurface, PublicationReadingFlow, SETTINGS,
};
use dioxus::prelude::*;

/// CSS classes for the `.nb-article-prose` element derived from user prefs.
pub fn article_prose_classes(prefs: &ArticleReaderPrefs) -> String {
    let font_cls = match prefs.font_family {
        ArticleFontFamily::EditorialSerif => "nb-font-editorial",
        ArticleFontFamily::CleanSans => "nb-font-clean-sans",
    };
    if prefs.drop_cap {
        format!("{font_cls} nb-dropcap")
    } else {
        font_cls.to_string()
    }
}

/// Inline CSS custom properties (`--article-size`, `--article-leading`) derived from user prefs.
pub fn article_prose_style(prefs: &ArticleReaderPrefs) -> String {
    let (size, leading) = match prefs.font_size {
        0 => ("1rem", "1.72"),
        1 => ("1.125rem", "1.78"),
        2 => ("1.25rem", "1.82"),
        _ => ("1.375rem", "1.85"),
    };
    format!("--article-size: {size}; --article-leading: {leading};")
}

/// Tailwind max-width container class for the reading column measure.
pub fn article_measure_class(prefs: &ArticleReaderPrefs) -> &'static str {
    match prefs.measure {
        ArticleMeasure::Narrow => "max-w-[60ch]",
        ArticleMeasure::Balanced => "max-w-[68ch]",
        ArticleMeasure::Wide => "max-w-[78ch]",
    }
}

/// Outer reading surface class (`Default` app theme vs. `Warm Paper`).
pub fn article_surface_class(prefs: &ArticleReaderPrefs) -> &'static str {
    match prefs.surface {
        ArticleSurface::Default => "bg-background text-foreground",
        ArticleSurface::Paper => "nb-surface-paper",
    }
}

#[component]
pub fn ArticleDisplayModal(
    on_close: EventHandler<()>,
    #[props(default = false)] show_reading_flow: bool,
) -> Element {
    let open = use_signal(|| true);
    let prefs = SETTINGS.resolve().articles().cloned();

    let save = move |next: ArticleReaderPrefs| {
        spawn(async move {
            settings_store::update_article_reader_prefs(next).await;
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Sm,
            class: "overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                DialogTitle { class: "text-base font-bold", "Reading Display" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-5 space-y-5 text-sm max-h-[75vh] overflow-y-auto scrollbar-styled",
                // Typeface
                div { class: "space-y-2",
                    p { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground",
                        "Typeface"
                    }
                    div { class: "grid grid-cols-2 gap-2",
                        for (fam, label, preview_cls) in [
                            (ArticleFontFamily::EditorialSerif, "Editorial Serif", "nb-font-editorial"),
                            (ArticleFontFamily::CleanSans, "Clean Sans", "nb-font-clean-sans"),
                        ] {
                            {
                                let active = prefs.font_family == fam;
                                let p = prefs.clone();
                                rsx! {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if active {
                                            "py-2.5 px-3 rounded-xl border-2 border-blue-500 bg-blue-500/10 text-blue-600 dark:text-blue-400 font-semibold transition cursor-pointer {preview_cls}"
                                        } else {
                                            "py-2.5 px-3 rounded-xl border border-border hover:bg-accent text-foreground transition cursor-pointer {preview_cls}"
                                        },
                                        onclick: move |_| {
                                            let mut next = p.clone();
                                            next.font_family = fam;
                                            save(next);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Text size
                div { class: "space-y-2",
                    p { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground",
                        "Text Size"
                    }
                    div { class: "grid grid-cols-4 gap-1.5",
                        for (idx, label) in [(0u8, "S"), (1u8, "M"), (2u8, "L"), (3u8, "XL")] {
                            {
                                let active = prefs.font_size == idx;
                                let p = prefs.clone();
                                rsx! {
                                    button {
                                        key: "sz-{idx}",
                                        r#type: "button",
                                        class: if active {
                                            "py-2 rounded-xl bg-blue-500 text-white font-semibold transition cursor-pointer"
                                        } else {
                                            "py-2 rounded-xl border border-border hover:bg-accent text-muted-foreground transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let mut next = p.clone();
                                            next.font_size = idx;
                                            save(next);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Column measure
                div { class: "space-y-2",
                    p { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground",
                        "Line Width"
                    }
                    div { class: "grid grid-cols-3 gap-1.5",
                        for (m, label) in [
                            (ArticleMeasure::Narrow, "Narrow"),
                            (ArticleMeasure::Balanced, "Balanced"),
                            (ArticleMeasure::Wide, "Wide"),
                        ] {
                            {
                                let active = prefs.measure == m;
                                let p = prefs.clone();
                                rsx! {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if active {
                                            "py-2 rounded-xl bg-blue-500/12 border border-blue-500/50 text-blue-500 font-semibold text-xs transition cursor-pointer"
                                        } else {
                                            "py-2 rounded-xl border border-border hover:bg-accent text-muted-foreground text-xs transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let mut next = p.clone();
                                            next.measure = m;
                                            save(next);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Paper surface
                div { class: "space-y-2",
                    p { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground",
                        "Paper Surface"
                    }
                    div { class: "grid grid-cols-2 gap-2",
                        for (surf, label, swatch) in [
                            (ArticleSurface::Default, "App Theme", "bg-background"),
                            (ArticleSurface::Paper, "Warm Paper", "nb-surface-paper"),
                        ] {
                            {
                                let active = prefs.surface == surf;
                                let p = prefs.clone();
                                rsx! {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if active {
                                            "py-2.5 px-3 rounded-xl border-2 border-blue-500 flex items-center gap-2 font-semibold text-xs transition cursor-pointer {swatch}"
                                        } else {
                                            "py-2.5 px-3 rounded-xl border border-border hover:border-foreground/30 flex items-center gap-2 text-xs transition cursor-pointer {swatch}"
                                        },
                                        onclick: move |_| {
                                            let mut next = p.clone();
                                            next.surface = surf;
                                            save(next);
                                        },
                                        span { class: "w-3.5 h-3.5 rounded-full border border-border/80 shrink-0 {swatch}" }
                                        span { "{label}" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Publication reading flow (Chapters vs. Continuous vertical stream)
                if show_reading_flow {
                    div { class: "space-y-2",
                        p { class: "text-[11px] font-semibold uppercase tracking-[0.14em] text-muted-foreground",
                            "Reading Flow"
                        }
                        div { class: "grid grid-cols-2 gap-2",
                            for (flow, label, desc) in [
                                (PublicationReadingFlow::Chapters, "Chapters", "Paginated by section"),
                                (PublicationReadingFlow::Continuous, "Continuous", "Seamless vertical stream"),
                            ] {
                                {
                                    let active = prefs.publication_reading_flow == flow;
                                    let p = prefs.clone();
                                    rsx! {
                                        button {
                                            key: "{label}",
                                            r#type: "button",
                                            class: if active {
                                                "py-2 px-3 rounded-xl border-2 border-blue-500 bg-blue-500/10 text-left transition cursor-pointer"
                                            } else {
                                                "py-2 px-3 rounded-xl border border-border hover:bg-accent text-left transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let mut next = p.clone();
                                                next.publication_reading_flow = flow;
                                                save(next);
                                            },
                                            div { class: if active { "text-xs font-semibold text-blue-600 dark:text-blue-400" } else { "text-xs font-semibold text-foreground" },
                                                "{label}"
                                            }
                                            div { class: "text-[11px] text-muted-foreground", "{desc}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Editorial switches
                div { class: "space-y-3 pt-3 border-t border-border/70",
                    {
                        let p = prefs.clone();
                        rsx! {
                            label { class: "flex items-center justify-between gap-3 cursor-pointer",
                                div {
                                    div { class: "font-medium text-foreground", "Opening drop cap" }
                                    div { class: "text-xs text-muted-foreground", "Classic broadsheet initial capital letter" }
                                }
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border accent-blue-500 w-4 h-4",
                                    checked: prefs.drop_cap,
                                    onchange: move |evt| {
                                        let mut next = p.clone();
                                        next.drop_cap = evt.checked();
                                        save(next);
                                    },
                                }
                            }
                        }
                    }
                    {
                        let p = prefs.clone();
                        rsx! {
                            label { class: "flex items-center justify-between gap-3 cursor-pointer",
                                div {
                                    div { class: "font-medium text-foreground", "Inline NIP-84 highlights" }
                                    div { class: "text-xs text-muted-foreground", "Tint highlighted passages directly inside prose" }
                                }
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border accent-blue-500 w-4 h-4",
                                    checked: prefs.show_inline_highlights,
                                    onchange: move |evt| {
                                        let mut next = p.clone();
                                        next.show_inline_highlights = evt.checked();
                                        save(next);
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
