//! Reader Display & Typography Settings Modal (`Aa`) shared by Bible & Quran readers.
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::settings_store::{
    self, AppSettingsStoreExt, ReaderFontFamily, SETTINGS,
};
use dioxus::prelude::*;

#[component]
pub fn ReaderDisplayModal(
    is_bible: bool,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let prefs = SETTINGS.resolve().faith().cloned().reader;

    let save = move |next: settings_store::FaithReaderPrefs| {
        spawn(async move {
            settings_store::update_faith_reader_prefs(next).await;
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Sm,
            class: "overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-base font-bold", "Reading Display" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 space-y-5 text-sm",
                // Font size
                div { class: "space-y-2",
                    p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground", "Text Size" }
                    div { class: "grid grid-cols-4 gap-1.5",
                        for (size_idx, label) in [(0u8, "S"), (1u8, "M"), (2u8, "L"), (3u8, "XL")] {
                            {
                                let active = prefs.font_size == size_idx;
                                let p = prefs.clone();
                                rsx! {
                                    button {
                                        key: "{size_idx}",
                                        r#type: "button",
                                        class: if active {
                                            "py-2 rounded-lg bg-primary text-primary-foreground font-semibold transition"
                                        } else {
                                            "py-2 rounded-lg border border-border hover:bg-accent text-muted-foreground transition"
                                        },
                                        onclick: move |_| {
                                            let mut next = p.clone();
                                            next.font_size = size_idx;
                                            save(next);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Font family
                div { class: "space-y-2",
                    p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground", "Typeface" }
                    div { class: "grid grid-cols-2 gap-2",
                        for (fam, label, preview_cls) in [
                            (ReaderFontFamily::Serif, "Book Serif", "font-serif"),
                            (ReaderFontFamily::Sans, "Clean Sans", "font-sans"),
                        ] {
                            {
                                let active = prefs.font_family == fam;
                                let p = prefs.clone();
                                rsx! {
                                    button {
                                        key: "{label}",
                                        r#type: "button",
                                        class: if active {
                                            "py-2.5 px-3 rounded-lg border-2 border-primary bg-primary/10 text-primary font-semibold transition {preview_cls}"
                                        } else {
                                            "py-2.5 px-3 rounded-lg border border-border hover:bg-accent text-foreground transition {preview_cls}"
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

                // Display toggles
                div { class: "space-y-3 pt-2 border-t border-border/60",
                    {
                        let p = prefs.clone();
                        rsx! {
                            label { class: "flex items-center justify-between gap-3 cursor-pointer",
                                span { "Show verse numbers" }
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border",
                                    checked: prefs.show_verse_numbers,
                                    onchange: move |evt| {
                                        let mut next = p.clone();
                                        next.show_verse_numbers = evt.checked();
                                        save(next);
                                    },
                                }
                            }
                        }
                    }
                    if is_bible {
                        {
                            let p = prefs.clone();
                            rsx! {
                                label { class: "flex items-center justify-between gap-3 cursor-pointer",
                                    span { "Words of Jesus in red" }
                                    input {
                                        r#type: "checkbox",
                                        class: "rounded border-border",
                                        checked: prefs.show_red_letter,
                                        onchange: move |evt| {
                                            let mut next = p.clone();
                                            next.show_red_letter = evt.checked();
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
                                    span { "Auto-follow audio verse highlight" }
                                    input {
                                        r#type: "checkbox",
                                        class: "rounded border-border",
                                        checked: prefs.auto_follow_audio,
                                        onchange: move |evt| {
                                            let mut next = p.clone();
                                            next.auto_follow_audio = evt.checked();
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
                                    span { "Auto-advance reader with audio" }
                                    input {
                                        r#type: "checkbox",
                                        class: "rounded border-border",
                                        checked: prefs.auto_advance_reader_with_audio,
                                        onchange: move |evt| {
                                            let mut next = p.clone();
                                            next.auto_advance_reader_with_audio = evt.checked();
                                            save(next);
                                        },
                                    }
                                }
                            }
                        }
                    }
                    {
                        let p = prefs.clone();
                        rsx! {
                            label { class: "flex items-center justify-between gap-3 cursor-pointer",
                                span { "Community highlight indicators" }
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border",
                                    checked: prefs.show_community_highlights,
                                    onchange: move |evt| {
                                        let mut next = p.clone();
                                        next.show_community_highlights = evt.checked();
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

/// Helper mapping `FaithReaderPrefs` into prose Tailwind classes.
pub fn reader_typography_classes(prefs: &settings_store::FaithReaderPrefs) -> String {
    let size = match prefs.font_size {
        0 => "text-base leading-7",
        1 => "text-lg leading-8",
        2 => "text-xl leading-9",
        _ => "text-2xl leading-10",
    };
    let fam = match prefs.font_family {
        ReaderFontFamily::Serif => "font-serif",
        ReaderFontFamily::Sans => "font-sans",
    };
    format!("{size} {fam}")
}
