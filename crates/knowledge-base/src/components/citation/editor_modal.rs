//! Citation Editor Modal — NKBIP-03 Regular Kinds 30–33
//!
//! Creates canonical immutable NKBIP-03 citation events (`nevent1…`):
//! - Kind 30 (Internal Nostr reference — normalizes `naddr1`/`nevent1`/`note1` into `c` tag)
//! - Kind 31 (External Web — validates HTTP(S) `u` URL)
//! - Kind 32 (Hardcopy — title, author, publisher, page range, DOI)
//! - Kind 33 (AI Prompt — model `llm`, model `version`, optional URL & summary)
use crate::components::icons::{BookOpenIcon, GlobeIcon, Link2Icon, SparklesIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::citation_store::{
    publish_external_citation, publish_hardcopy_citation, publish_internal_citation,
    publish_prompt_citation, CachedCitation,
};
use crate::utils::is_valid_http_url;
use crate::utils::nkbip03::Citation;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum CitationEditorTab {
    #[default]
    Internal,
    External,
    Hardcopy,
    Prompt,
}

impl CitationEditorTab {
    fn label(&self) -> &'static str {
        match self {
            CitationEditorTab::Internal => "Nostr",
            CitationEditorTab::External => "Web",
            CitationEditorTab::Hardcopy => "Book",
            CitationEditorTab::Prompt => "AI",
        }
    }

    fn description(&self) -> &'static str {
        match self {
            CitationEditorTab::Internal => "Kind 30 — Reference another Nostr event (naddr, nevent, or coordinate)",
            CitationEditorTab::External => "Kind 31 — Cite an external web page or article",
            CitationEditorTab::Hardcopy => "Kind 32 — Cite a physical book, paper, or journal",
            CitationEditorTab::Prompt => "Kind 33 — Cite an AI / LLM prompt and response",
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct CitationEditorModalProps {
    pub show: Signal<bool>,
    #[props(default = None)]
    pub citation_to_edit: Option<CachedCitation>,
    /// Callback invoked with the canonical `nevent1…` of the published citation.
    #[props(default = None)]
    pub on_save: Option<EventHandler<String>>,
}

#[component]
pub fn CitationEditorModal(mut props: CitationEditorModalProps) -> Element {
    let open = use_signal(|| true);
    let mut active_tab = use_signal(|| CitationEditorTab::Internal);
    let mut title = use_signal(String::new);
    let mut author = use_signal(String::new);
    let mut cited_text = use_signal(String::new);
    let mut coordinate = use_signal(String::new);
    let mut url = use_signal(String::new);
    let mut page_range = use_signal(String::new);
    let mut publisher = use_signal(String::new);
    let mut doi = use_signal(String::new);
    let mut llm = use_signal(String::new);
    let mut llm_version = use_signal(String::new);
    let mut conversation_summary = use_signal(String::new);
    let mut prompt_url = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let session_token = use_stale_guard();
    let save_request_id = use_stale_guard();
    let is_cloning = props.citation_to_edit.is_some();

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            active_tab.read().label(),
            &title.read(),
            &author.read(),
            &cited_text.read(),
            &coordinate.read(),
            &url.read(),
            &page_range.read(),
            &publisher.read(),
            &doi.read(),
            &llm.read(),
            &llm_version.read(),
            &conversation_summary.read(),
            &prompt_url.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(use_reactive(
        (&*props.show.read(), &props.citation_to_edit),
        move |(is_shown, citation)| {
            if is_shown {
                title.set(String::new());
                author.set(String::new());
                cited_text.set(String::new());
                coordinate.set(String::new());
                url.set(String::new());
                page_range.set(String::new());
                publisher.set(String::new());
                doi.set(String::new());
                llm.set(String::new());
                llm_version.set(String::new());
                conversation_summary.set(String::new());
                prompt_url.set(String::new());

                if let Some(ref cached) = citation {
                    match &cached.citation {
                        Citation::Internal(c) => {
                            active_tab.set(CitationEditorTab::Internal);
                            coordinate.set(c.coordinate.clone());
                            title.set(c.base.title.clone());
                            author.set(c.base.author.clone());
                            cited_text.set(c.base.content.clone());
                        }
                        Citation::ExternalWeb(c) => {
                            active_tab.set(CitationEditorTab::External);
                            url.set(c.url.clone());
                            title.set(c.base.title.clone());
                            author.set(c.base.author.clone());
                            cited_text.set(c.base.content.clone());
                        }
                        Citation::Hardcopy(c) => {
                            active_tab.set(CitationEditorTab::Hardcopy);
                            title.set(c.base.title.clone());
                            author.set(c.base.author.clone());
                            cited_text.set(c.base.content.clone());
                            page_range.set(c.page_range.clone().unwrap_or_default());
                            publisher.set(c.published_by.clone().unwrap_or_default());
                            doi.set(c.doi.clone().unwrap_or_default());
                        }
                        Citation::Prompt(c) => {
                            active_tab.set(CitationEditorTab::Prompt);
                            llm.set(c.llm.clone());
                            llm_version.set(c.version.clone().unwrap_or_default());
                            title.set(c.base.title.clone());
                            author.set(c.base.author.clone());
                            cited_text.set(c.base.content.clone());
                            conversation_summary.set(c.base.summary.clone().unwrap_or_default());
                            prompt_url.set(c.url.clone().unwrap_or_default());
                        }
                    }
                } else {
                    active_tab.set(CitationEditorTab::Internal);
                }
                error.set(None);
                session_token.bump();
                unsaved.mark_saved(*content_hash.peek());
            } else {
                unsaved.mark_saved(*content_hash.peek());
            }
        },
    ));

    let close_modal = move |_| {
        unsaved.mark_saved(*content_hash.peek());
        props.show.set(false);
    };

    let is_valid = use_memo(move || {
        let has_cited_text = !cited_text.read().trim().is_empty();
        match *active_tab.read() {
            CitationEditorTab::Internal => has_cited_text && !coordinate.read().trim().is_empty(),
            CitationEditorTab::External => has_cited_text && is_valid_http_url(url.read().trim()),
            CitationEditorTab::Hardcopy => {
                has_cited_text
                    && !title.read().trim().is_empty()
                    && !author.read().trim().is_empty()
            }
            CitationEditorTab::Prompt => {
                let prompt_url_str = prompt_url.read();
                let prompt_url_valid =
                    prompt_url_str.trim().is_empty() || is_valid_http_url(prompt_url_str.trim());
                has_cited_text && !llm.read().trim().is_empty() && prompt_url_valid
            }
        }
    });

    let handle_save = move |_| {
        if !*is_valid.read() {
            return;
        }
        saving.set(true);
        error.set(None);
        let current_tab = *active_tab.read();
        let title_val = title.read().trim().to_string();
        let author_val = author.read().trim().to_string();
        let cited_text_val = cited_text.read().clone();
        let coordinate_val = coordinate.read().trim().to_string();
        let url_val = url.read().trim().to_string();
        let page_range_val = page_range.read().trim().to_string();
        let publisher_val = publisher.read().trim().to_string();
        let doi_val = doi.read().trim().to_string();
        let llm_val = llm.read().trim().to_string();
        let llm_ver_val = llm_version.read().trim().to_string();
        let summary_val = conversation_summary.read().trim().to_string();
        let prompt_url_val = prompt_url.read().trim().to_string();
        let on_save = props.on_save;
        let mut show = props.show;
        let save_request = save_request_id.bump();
        let my_token = session_token.current();

        spawn(async move {
            fn opt(s: &str) -> Option<&str> {
                (!s.is_empty()).then_some(s)
            }
            let result = match current_tab {
                CitationEditorTab::Internal => {
                    publish_internal_citation(
                        &coordinate_val,
                        &cited_text_val,
                        opt(&title_val),
                        opt(&author_val),
                    )
                    .await
                }
                CitationEditorTab::External => {
                    publish_external_citation(
                        &url_val,
                        &cited_text_val,
                        opt(&title_val),
                        opt(&author_val),
                    )
                    .await
                }
                CitationEditorTab::Hardcopy => {
                    publish_hardcopy_citation(
                        &title_val,
                        &author_val,
                        &cited_text_val,
                        opt(&page_range_val),
                        opt(&publisher_val),
                        opt(&doi_val),
                    )
                    .await
                }
                CitationEditorTab::Prompt => {
                    publish_prompt_citation(
                        &llm_val,
                        opt(&llm_ver_val),
                        &cited_text_val,
                        opt(&summary_val),
                        opt(&prompt_url_val),
                        opt(&title_val),
                        opt(&author_val),
                    )
                    .await
                }
            };
            if session_token.current() != my_token {
                if save_request_id.current() == save_request {
                    saving.set(false);
                }
                return;
            }
            match result {
                Ok(nevent) => {
                    unsaved.mark_saved(*content_hash.peek());
                    if let Some(ref handler) = on_save {
                        handler.call(nevent);
                    }
                    show.set(false);
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }
            if save_request_id.current() == save_request {
                saving.set(false);
            }
        });
    };

    if !*props.show.read() {
        return rsx! {};
    }

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "bg-background rounded-2xl max-h-[85vh] overflow-hidden flex flex-col".to_string(),
            on_close: move |_| {
                unsaved.mark_saved(*content_hash.peek());
                props.show.set(false);
            },
            div { class: "flex items-center justify-between px-6 py-4 border-b border-border",
                DialogTitle { class: "text-lg font-semibold",
                    if is_cloning { "Publish Revised Citation" } else { "New Citation" }
                }
                button {
                    r#type: "button",
                    class: "p-2 text-muted-foreground hover:text-foreground rounded-full hover:bg-accent transition cursor-pointer",
                    onclick: close_modal,
                    aria_label: "Close",
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "flex border-b border-border px-4 overflow-x-auto scrollbar-hide",
                for tab in [
                    CitationEditorTab::Internal,
                    CitationEditorTab::External,
                    CitationEditorTab::Hardcopy,
                    CitationEditorTab::Prompt,
                ] {
                    {
                        let is_active = *active_tab.read() == tab;
                        rsx! {
                            button {
                                key: "{tab.label()}",
                                r#type: "button",
                                class: if is_active {
                                    "flex items-center gap-2 px-4 py-3 text-sm font-semibold border-b-2 border-primary text-primary shrink-0 cursor-pointer"
                                } else {
                                    "flex items-center gap-2 px-4 py-3 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(tab),
                                match tab {
                                    CitationEditorTab::Internal => rsx! { Link2Icon { class: "w-4 h-4".to_string() } },
                                    CitationEditorTab::External => rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                                    CitationEditorTab::Hardcopy => rsx! { BookOpenIcon { class: "w-4 h-4".to_string() } },
                                    CitationEditorTab::Prompt => rsx! { SparklesIcon { class: "w-4 h-4".to_string() } },
                                }
                                "{tab.label()}"
                            }
                        }
                    }
                }
            }
            div { class: "flex-1 overflow-y-auto scrollbar-styled p-6 space-y-4",
                p { class: "text-xs text-muted-foreground", "{active_tab.read().description()}" }
                match *active_tab.read() {
                    CitationEditorTab::Internal => rsx! {
                        div { class: "space-y-1.5",
                            label { class: "text-sm font-medium", "Nostr Reference *" }
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                placeholder: "naddr1…, nevent1…, note1…, or kind:pubkey:id",
                                value: "{coordinate}",
                                oninput: move |e| coordinate.set(e.value()),
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Automatically normalized into the canonical NKBIP-03 `c` tag with relay hint."
                            }
                        }
                    },
                    CitationEditorTab::External => rsx! {
                        div { class: "space-y-1.5",
                            label { class: "text-sm font-medium", "Web URL *" }
                            input {
                                r#type: "url",
                                class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                placeholder: "https://…",
                                value: "{url}",
                                oninput: move |e| url.set(e.value()),
                            }
                        }
                    },
                    CitationEditorTab::Hardcopy => rsx! {
                        div { class: "space-y-1.5",
                            label { class: "text-sm font-medium", "Publisher" }
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                placeholder: "Publisher name",
                                value: "{publisher}",
                                oninput: move |e| publisher.set(e.value()),
                            }
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            div { class: "space-y-1.5",
                                label { class: "text-sm font-medium", "Page Range" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    placeholder: "pp. 42-56",
                                    value: "{page_range}",
                                    oninput: move |e| page_range.set(e.value()),
                                }
                            }
                            div { class: "space-y-1.5",
                                label { class: "text-sm font-medium", "DOI" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    placeholder: "10.1234/…",
                                    value: "{doi}",
                                    oninput: move |e| doi.set(e.value()),
                                }
                            }
                        }
                    },
                    CitationEditorTab::Prompt => rsx! {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            div { class: "space-y-1.5",
                                label { class: "text-sm font-medium", "AI Model *" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    placeholder: "e.g., Gemini, Claude, Llama",
                                    value: "{llm}",
                                    oninput: move |e| llm.set(e.value()),
                                }
                            }
                            div { class: "space-y-1.5",
                                label { class: "text-sm font-medium", "Model Version" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    placeholder: "e.g., 2.5-pro, 3.7-sonnet",
                                    value: "{llm_version}",
                                    oninput: move |e| llm_version.set(e.value()),
                                }
                            }
                        }
                        div { class: "space-y-1.5",
                            label { class: "text-sm font-medium", "Conversation URL" }
                            input {
                                r#type: "url",
                                class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                placeholder: "Optional link to shared conversation",
                                value: "{prompt_url}",
                                oninput: move |e| prompt_url.set(e.value()),
                            }
                        }
                        div { class: "space-y-1.5",
                            label { class: "text-sm font-medium", "Conversation Summary" }
                            textarea {
                                class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm min-h-[76px] resize-y focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                placeholder: "Optional context summary",
                                value: "{conversation_summary}",
                                oninput: move |e| conversation_summary.set(e.value()),
                            }
                        }
                    },
                }
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                    div { class: "space-y-1.5",
                        label { class: "text-sm font-medium",
                            if *active_tab.read() == CitationEditorTab::Hardcopy { "Title *" } else { "Title" }
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            placeholder: "Source title",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }
                    div { class: "space-y-1.5",
                        label { class: "text-sm font-medium",
                            if *active_tab.read() == CitationEditorTab::Hardcopy { "Author *" } else { "Author" }
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            placeholder: "Author name",
                            value: "{author}",
                            oninput: move |e| author.set(e.value()),
                        }
                    }
                }
                div { class: "space-y-1.5",
                    label { class: "text-sm font-medium", "Cited Text *" }
                    textarea {
                        class: "w-full px-3.5 py-2 bg-muted/50 border border-border rounded-xl text-sm min-h-[120px] resize-y focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        placeholder: "The quoted or cited passage…",
                        value: "{cited_text}",
                        oninput: move |e| cited_text.set(e.value()),
                    }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/30 rounded-xl",
                        p { class: "text-sm text-destructive", "{err}" }
                    }
                }
            }
            div { class: "flex items-center justify-end gap-2.5 px-6 py-4 border-t border-border bg-muted/20",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-medium text-muted-foreground hover:text-foreground rounded-full hover:bg-accent transition cursor-pointer",
                    onclick: close_modal,
                    {tr("common.cancel")}
                }
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                    disabled: !*is_valid.read() || *saving.read(),
                    onclick: handle_save,
                    if *saving.read() {
                        "Publishing…"
                    } else if is_cloning {
                        "Publish Revision"
                    } else {
                        "Publish Citation"
                    }
                }
            }
        }
    }
}
