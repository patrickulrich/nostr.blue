//! Citation Picker Modal (NKBIP-03)
//!
//! Select citations to insert into `/wiki/new` and `/publications/new`:
//! - Gated on `HAS_SIGNER` + `USER_RELAYS_APPLIED`
//! - Exposes all 7 canonical NKBIP-03 citation styles (`end`, `foot`, `foot-end`, `inline`,
//!   `quote`, `prompt-end`, `prompt-inline`)
//! - Emits canonical bracketed markup `[[citation::<style>::nevent1...]]`.
use super::card::CitationCardCompact;
use crate::components::icons::{SearchIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::citation_store::{
    fetch_citations_by_author, CachedCitation, CITATION_STORE_INITIALIZED, USER_CITATIONS,
};
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::{auth_store, nostr_client};
use crate::utils::nkbip03::{Citation, CitationStyle};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

/// Citation selection result.
#[derive(Clone, Debug)]
pub struct CitationSelection {
    /// Generated bracketed markup (`[[citation::<style>::nevent1...]]`).
    pub markup: String,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum PickerTab {
    #[default]
    MyCitations,
    Search,
}

#[derive(Props, Clone, PartialEq)]
pub struct CitationPickerModalProps {
    pub show: Signal<bool>,
    pub on_select: EventHandler<CitationSelection>,
}

const ALL_STYLES: &[(CitationStyle, &str, &str)] = &[
    (CitationStyle::End, "Endnote", "Listed in endnotes at document end"),
    (CitationStyle::Foot, "Footnote", "Shown at bottom of section"),
    (CitationStyle::FootEnd, "Footnote + Endnote", "Footnote linked to full endnote"),
    (CitationStyle::Inline, "Inline", "(Author, Year) inline reference"),
    (CitationStyle::Quote, "Block Quote", "Quoted excerpt with attribution"),
    (CitationStyle::PromptEnd, "AI Prompt Endnote", "AI conversation cited in endnotes"),
    (CitationStyle::PromptInline, "AI Prompt Inline", "Inline AI prompt reference"),
];

#[component]
pub fn CitationPickerModal(mut props: CitationPickerModalProps) -> Element {
    let open = use_signal(|| true);
    let mut active_tab = use_signal(|| PickerTab::MyCitations);
    let mut search_query = use_signal(String::new);
    let mut selected_citation = use_signal(|| None::<CachedCitation>);
    let mut selected_style = use_signal(|| CitationStyle::End);
    let mut loading = use_signal(|| false);
    let load_guard = use_stale_guard();
    let mut citations = use_signal(Vec::<CachedCitation>::new);

    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_ready = *USER_RELAYS_APPLIED.read();
    let active_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
    let is_shown = *props.show.read();

    use_effect(use_reactive(
        (&is_shown, &has_signer, &relays_ready, &active_pubkey),
        move |(shown, signer_ready, user_relays_ready, pk_opt)| {
            if !shown {
                load_guard.bump();
                loading.set(false);
                selected_citation.set(None);
                selected_style.set(CitationStyle::End);
                search_query.set(String::new());
                return;
            }
            let Some(pk) = pk_opt.filter(|s| !s.trim().is_empty()) else {
                load_guard.bump();
                citations.set(Vec::new());
                selected_citation.set(None);
                loading.set(false);
                return;
            };
            if !signer_ready || !user_relays_ready {
                citations.set(Vec::new());
                selected_citation.set(None);
                return;
            }
            selected_citation.set(None);
            let cached_group = if *CITATION_STORE_INITIALIZED.peek() {
                USER_CITATIONS.peek().clone()
            } else {
                Default::default()
            };
            let cached_for_pk: Vec<CachedCitation> = cached_group
                .all()
                .into_iter()
                .filter(|c| c.event.pubkey.to_hex().eq_ignore_ascii_case(&pk))
                .collect();
            let has_cached = !cached_for_pk.is_empty();
            citations.set(cached_for_pk);
            let version = load_guard.bump();
            let session_gen = auth_store::session_generation();
            loading.set(!has_cached);
            spawn(async move {
                match fetch_citations_by_author(&pk, 150).await {
                    Ok(group) => {
                        if !load_guard.is_stale(version)
                            && auth_store::session_current(session_gen)
                            && *props.show.peek()
                        {
                            citations.set(group.all());
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        crate::utils::log_fetch_error("citations", e);
                        if !load_guard.is_stale(version)
                            && auth_store::session_current(session_gen)
                            && *props.show.peek()
                        {
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let citations_to_display = use_memo(move || {
        let all = citations.read().clone();
        let query = search_query.read().trim().to_lowercase();
        if query.is_empty() {
            all
        } else {
            all.into_iter()
                .filter(|citation| {
                    let base = citation.citation.base();
                    base.title.to_lowercase().contains(&query)
                        || base.author.to_lowercase().contains(&query)
                        || base.content.to_lowercase().contains(&query)
                })
                .take(50)
                .collect()
        }
    });

    let markup_preview = use_memo(move || {
        if let Some(ref citation) = *selected_citation.read() {
            let identifier = citation.identifier();
            let style = *selected_style.read();
            style.format_markup(&identifier)
        } else {
            String::new()
        }
    });

    let close_modal = move |_| {
        props.show.set(false);
    };

    let handle_citation_click = move |citation: CachedCitation| {
        if matches!(citation.citation, Citation::Prompt(_)) {
            selected_style.set(CitationStyle::PromptEnd);
        } else if matches!(
            *selected_style.peek(),
            CitationStyle::PromptEnd | CitationStyle::PromptInline
        ) {
            selected_style.set(CitationStyle::End);
        }
        selected_citation.set(Some(citation));
    };

    let handle_insert = move |_| {
        if let Some(citation) = selected_citation.peek().clone() {
            let identifier = citation.identifier();
            let style = *selected_style.peek();
            let markup = style.format_markup(&identifier);
            props.on_select.call(CitationSelection { markup });
            props.show.set(false);
        }
    };

    if !is_shown {
        return rsx! {};
    }

    rsx! {
        Modal {
            open,
            size: ModalSize::Xl,
            class: "bg-background rounded-2xl max-h-[85vh] overflow-hidden flex flex-col".to_string(),
            on_close: move |_| props.show.set(false),
            div { class: "flex items-center justify-between px-6 py-4 border-b border-border",
                DialogTitle { class: "text-lg font-semibold", "Insert NKBIP-03 Citation" }
                button {
                    r#type: "button",
                    class: "p-2 text-muted-foreground hover:text-foreground rounded-full hover:bg-accent transition cursor-pointer",
                    onclick: close_modal,
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "px-6 py-3 border-b border-border space-y-3",
                div { class: "flex gap-2",
                    button {
                        r#type: "button",
                        class: if *active_tab.read() == PickerTab::MyCitations {
                            "px-3.5 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                        } else {
                            "px-3.5 py-1.5 text-xs font-medium rounded-full text-muted-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| {
                            active_tab.set(PickerTab::MyCitations);
                            search_query.set(String::new());
                        },
                        {tr("kb.my_citations")}
                    }
                    button {
                        r#type: "button",
                        class: if *active_tab.read() == PickerTab::Search {
                            "px-3.5 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                        } else {
                            "px-3.5 py-1.5 text-xs font-medium rounded-full text-muted-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| active_tab.set(PickerTab::Search),
                        "Filter"
                    }
                }
                if *active_tab.read() == PickerTab::Search {
                    div { class: "relative",
                        div { class: "absolute inset-y-0 left-3 flex items-center pointer-events-none",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                        }
                        input {
                            r#type: "text",
                            class: "w-full pl-10 pr-4 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            placeholder: "Filter by title, author, or quote…",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                        }
                    }
                }
            }
            div { class: "flex-1 overflow-hidden flex flex-col md:flex-row",
                div { class: "flex-1 overflow-y-auto scrollbar-styled p-4 border-b md:border-b-0 md:border-r border-border",
                    if !has_signer {
                        div { class: "text-center py-8 text-sm text-muted-foreground",
                            p { "Sign in to load your citation library." }
                        }
                    } else if *loading.read() {
                        div { class: "flex items-center justify-center py-8",
                            div { class: "animate-spin rounded-full h-7 w-7 border-b-2 border-primary" }
                        }
                    } else if citations_to_display.read().is_empty() {
                        div { class: "text-center py-8 text-sm text-muted-foreground",
                            p { "No citations found. Create citations on /citations first." }
                        }
                    } else {
                        div { class: "space-y-2",
                            for citation in citations_to_display.read().iter() {
                                {
                                    let is_selected = selected_citation
                                        .read()
                                        .as_ref()
                                        .is_some_and(|s| s.event.id == citation.event.id);
                                    let ring = if is_selected { "ring-2 ring-primary rounded-xl" } else { "" };
                                    rsx! {
                                        div { key: "{citation.event.id.to_hex()}", class: "{ring}",
                                            CitationCardCompact {
                                                citation: citation.clone(),
                                                on_click: handle_citation_click,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "w-full md:w-80 p-4 bg-muted/25 flex flex-col overflow-y-auto scrollbar-styled",
                    if selected_citation.read().is_some() {
                        div { class: "space-y-2.5 mb-4",
                            h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Citation Style"
                            }
                            div { class: "space-y-1",
                                for (style, label, desc) in ALL_STYLES.iter().copied() {
                                    {render_style_option(style, label, desc, selected_style)}
                                }
                            }
                        }
                        div { class: "space-y-1.5 mb-4",
                            h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Markup Preview"
                            }
                            div { class: "p-2.5 bg-muted rounded-xl text-[11px] font-mono break-all",
                                "{markup_preview}"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2.5 bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition text-sm font-medium cursor-pointer",
                            onclick: handle_insert,
                            "Insert Citation"
                        }
                    } else {
                        div { class: "flex-1 flex items-center justify-center text-center text-sm text-muted-foreground",
                            p { "Select a citation to choose its NKBIP-03 style" }
                        }
                    }
                }
            }
        }
    }
}

fn render_style_option(
    style: CitationStyle,
    label: &str,
    description: &str,
    mut selected: Signal<CitationStyle>,
) -> Element {
    let is_selected = *selected.read() == style;
    rsx! {
        button {
            key: "{label}",
            r#type: "button",
            class: if is_selected {
                "w-full flex items-center gap-2.5 px-2.5 py-2 rounded-xl border border-primary bg-primary/10 text-left cursor-pointer"
            } else {
                "w-full flex items-center gap-2.5 px-2.5 py-2 rounded-xl border border-transparent hover:bg-accent text-left transition cursor-pointer"
            },
            onclick: move |_| selected.set(style),
            div { class: if is_selected {
                    "w-3.5 h-3.5 rounded-full border-2 border-primary flex items-center justify-center shrink-0"
                } else {
                    "w-3.5 h-3.5 rounded-full border-2 border-muted-foreground shrink-0"
                },
                if is_selected {
                    div { class: "w-1.5 h-1.5 rounded-full bg-primary" }
                }
            }
            div { class: "flex-1 min-w-0",
                p { class: "text-xs font-semibold text-foreground", "{label}" }
                p { class: "text-[11px] text-muted-foreground truncate", "{description}" }
            }
        }
    }
}
