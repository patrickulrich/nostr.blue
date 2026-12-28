//! Add / Edit NIP-B0 Web Bookmark Modal (`kind 39701`).
//!
//! Guards auto-fetched OpenGraph metadata with `use_stale_guard()` and only
//! fills blank fields so user edits are never clobbered. Provides interactive
//! tag chips instead of raw comma-only text.
use crate::components::icons::{LinkIcon, RefreshIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard;
use crate::stores::webbookmarks;
use crate::utils::url_metadata::fetch_url_metadata;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;

#[derive(Clone, PartialEq)]
pub enum BookmarkModalMode {
    Add,
    AddPrefilled {
        url: String,
        title: Option<String>,
        description: Option<String>,
    },
    Edit(NostrEvent),
}

#[component]
pub fn WebBookmarkModal(
    mode: BookmarkModalMode,
    on_close: EventHandler<()>,
    on_success: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let is_edit = matches!(mode, BookmarkModalMode::Edit(_));

    let (init_url, init_title, init_desc, init_img, init_tags) = match &mode {
        BookmarkModalMode::Add => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            Vec::new(),
        ),
        BookmarkModalMode::AddPrefilled {
            url: u,
            title: t,
            description: d,
        } => (
            u.clone(),
            t.clone().unwrap_or_default(),
            d.clone().unwrap_or_default(),
            String::new(),
            Vec::new(),
        ),
        BookmarkModalMode::Edit(ev) => {
            let raw = webbookmarks::get_url(ev).unwrap_or_default();
            let display_url = webbookmarks::safe_full_url(&raw).unwrap_or(raw);
            (
                display_url,
                webbookmarks::get_title(ev).unwrap_or_default(),
                ev.content.clone(),
                webbookmarks::get_image(ev).unwrap_or_default(),
                webbookmarks::get_display_hashtags(ev),
            )
        }
    };

    let mut url = use_signal(|| init_url);
    let mut title = use_signal(|| init_title);
    let mut description = use_signal(|| init_desc);
    let mut image_url = use_signal(|| init_img);
    let mut tags = use_signal(|| init_tags);
    let mut tag_input = use_signal(String::new);
    let mut is_fetching_meta = use_signal(|| false);
    let mut is_saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let meta_guard = use_stale_guard();

    let mut add_tag_from_input = move || {
        let raw = tag_input.read().clone();
        let pieces: Vec<String> = raw
            .split([',', ' '])
            .map(|s| s.trim().trim_start_matches('#').to_lowercase())
            .filter(|s| !s.is_empty() && s != "favorite" && s != "archived")
            .collect();
        if !pieces.is_empty() {
            let mut next = tags.read().clone();
            for p in pieces {
                if !next.contains(&p) {
                    next.push(p);
                }
            }
            tags.set(next);
        }
        tag_input.set(String::new());
    };

    let mut trigger_metadata_fetch = move |raw_url: String| {
        let trimmed = raw_url.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some(valid_url) = webbookmarks::safe_full_url(&trimmed) else {
            return;
        };
        let stamp = meta_guard.bump();
        is_fetching_meta.set(true);
        spawn(async move {
            match fetch_url_metadata(valid_url).await {
                Ok(meta) => {
                    if meta_guard.is_stale(stamp) {
                        return;
                    }
                    // Only populate BLANK fields so manual edits are preserved.
                    if title.peek().trim().is_empty()
                        && let Some(t) = meta.title.filter(|s| !s.trim().is_empty())
                    {
                        title.set(t);
                    }
                    if description.peek().trim().is_empty()
                        && let Some(d) = meta.description.filter(|s| !s.trim().is_empty())
                    {
                        description.set(d);
                    }
                    if image_url.peek().trim().is_empty()
                        && let Some(img) = meta.image.filter(|u| is_valid_http_url(u))
                    {
                        image_url.set(img);
                    }
                }
                Err(e) => {
                    log::debug!("Web bookmark metadata fetch skipped: {e}");
                }
            }
            if !meta_guard.is_stale(stamp) {
                is_fetching_meta.set(false);
            }
        });
    };

    let prefilled_url_for_meta = match &mode {
        BookmarkModalMode::AddPrefilled { url, .. } => Some(url.clone()),
        BookmarkModalMode::Add | BookmarkModalMode::Edit(_) => None,
    };
    let mut prefill_meta_triggered = use_signal(|| false);
    use_effect(move || {
        if !*prefill_meta_triggered.peek()
            && let Some(ref u) = prefilled_url_for_meta
            && !u.trim().is_empty()
        {
            prefill_meta_triggered.set(true);
            trigger_metadata_fetch(u.clone());
        }
    });

    let original_event_for_edit = match &mode {
        BookmarkModalMode::Edit(ev) => Some(ev.clone()),
        BookmarkModalMode::Add | BookmarkModalMode::AddPrefilled { .. } => None,
    };

    let handle_submit = move |e: FormEvent| {
        e.prevent_default();
        if *is_saving.peek() {
            return;
        }
        add_tag_from_input();
        let raw_u = url.read().trim().to_string();
        if raw_u.is_empty() {
            error.set(Some("URL is required".to_string()));
            return;
        }
        if webbookmarks::safe_full_url(&raw_u).is_none() {
            error.set(Some("Enter a valid http:// or https:// URL".to_string()));
            return;
        }
        let img_str = image_url.read().trim().to_string();
        if !img_str.is_empty() && !is_valid_http_url(&img_str) {
            error.set(Some("Cover image must be a valid http:// or https:// URL".to_string()));
            return;
        }
        error.set(None);
        is_saving.set(true);

        let title_opt = {
            let s = title.read().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let desc_opt = {
            let s = description.read().trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let img_opt = (!img_str.is_empty()).then_some(img_str);
        let mut final_tags = tags.read().clone();
        // Preserve system hashtags (`favorite`, `archived`) on edit
        if let Some(ref orig) = original_event_for_edit {
            if webbookmarks::is_favorite(orig) && !final_tags.iter().any(|t| t == "favorite") {
                final_tags.push("favorite".to_string());
            }
            if webbookmarks::is_archived(orig) && !final_tags.iter().any(|t| t == "archived") {
                final_tags.push("archived".to_string());
            }
        }

        let published_at_opt = original_event_for_edit
            .as_ref()
            .and_then(webbookmarks::get_published_at)
            .map(|ts| ts.as_secs());

        spawn(async move {
            let res = if is_edit {
                webbookmarks::update_webbookmark(
                    raw_u,
                    title_opt,
                    desc_opt,
                    img_opt,
                    published_at_opt,
                    final_tags,
                )
                .await
            } else {
                webbookmarks::add_webbookmark(
                    raw_u, title_opt, desc_opt, img_opt, None, final_tags,
                )
                .await
            };
            is_saving.set(false);
            match res {
                Ok(()) => {
                    on_success.call(());
                    on_close.call(());
                }
                Err(err) => {
                    error.set(Some(err));
                }
            }
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "max-h-[90vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "px-5 py-4 border-b border-border flex items-center justify-between gap-2 shrink-0",
                div { class: "flex items-center gap-2",
                    LinkIcon { class: "w-5 h-5 text-blue-500".to_string() }
                    DialogTitle { class: "text-base font-bold",
                        if is_edit { "Edit Web Bookmark" } else { "Save Web Link" }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            form {
                class: "p-5 space-y-4 overflow-y-auto scrollbar-styled",
                onsubmit: handle_submit,
                if let Some(err) = error.read().as_ref() {
                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/20 text-xs text-destructive",
                        "{err}"
                    }
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold text-foreground", "URL" }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 disabled:opacity-60",
                            r#type: "url",
                            placeholder: "https://example.com/article",
                            disabled: is_edit,
                            value: "{url}",
                            oninput: move |e| url.set(e.value()),
                            onblur: move |_| {
                                if !is_edit {
                                    trigger_metadata_fetch(url.read().clone());
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-2 rounded-xl border border-border hover:bg-accent text-xs font-medium inline-flex items-center gap-1.5 shrink-0 transition cursor-pointer disabled:opacity-50",
                            disabled: *is_fetching_meta.read() || url.read().trim().is_empty(),
                            onclick: move |_| trigger_metadata_fetch(url.read().clone()),
                            RefreshIcon {
                                class: if *is_fetching_meta.read() {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            "Fetch"
                        }
                    }
                    if is_edit {
                        p { class: "text-[11px] text-muted-foreground",
                            "NIP-B0 identifies web bookmarks by their URL (`d` tag)."
                        }
                    }
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold text-foreground", "Title" }
                    input {
                        class: "w-full px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        r#type: "text",
                        placeholder: "Page title",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold text-foreground", "Notes / Description" }
                    textarea {
                        class: "w-full px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-y",
                        rows: "3",
                        placeholder: "Why is this link worth saving?",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }

                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold text-foreground", "Preview Image URL (optional)" }
                    input {
                        class: "w-full px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        r#type: "url",
                        placeholder: "https://example.com/og-image.png",
                        value: "{image_url}",
                        oninput: move |e| image_url.set(e.value()),
                    }
                    if !image_url.read().trim().is_empty() && is_valid_http_url(image_url.read().trim()) {
                        div { class: "mt-2 rounded-xl overflow-hidden border border-border/60 max-h-36 bg-muted",
                            img {
                                src: "{image_url}",
                                alt: "Link preview",
                                class: "w-full h-36 object-cover",
                            }
                        }
                    }
                }

                // Interactive tag chips
                div { class: "space-y-2",
                    label { class: "text-xs font-semibold text-foreground", "Tags" }
                    if !tags.read().is_empty() {
                        div { class: "flex flex-wrap gap-1.5",
                            for tag in tags.read().iter().cloned() {
                                {
                                    let t_rm = tag.clone();
                                    rsx! {
                                        span {
                                            key: "chip-{tag}",
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 text-xs font-medium",
                                            "#{tag}"
                                            button {
                                                r#type: "button",
                                                class: "hover:text-foreground cursor-pointer",
                                                aria_label: "Remove tag {tag}",
                                                onclick: move |_| {
                                                    let mut next = tags.read().clone();
                                                    next.retain(|x| x != &t_rm);
                                                    tags.set(next);
                                                },
                                                XIcon { class: "w-3 h-3".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            r#type: "text",
                            placeholder: "Add tag (press Enter or comma)",
                            value: "{tag_input}",
                            oninput: move |e| {
                                let val = e.value();
                                if val.contains(',') {
                                    tag_input.set(val);
                                    add_tag_from_input();
                                } else {
                                    tag_input.set(val);
                                }
                            },
                            onkeydown: move |e: KeyboardEvent| {
                                if e.key() == Key::Enter {
                                    e.prevent_default();
                                    add_tag_from_input();
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl bg-muted hover:bg-accent text-xs font-medium transition cursor-pointer",
                            onclick: move |_| add_tag_from_input(),
                            "Add"
                        }
                    }
                }

                div { class: "flex items-center justify-end gap-2 pt-3 border-t border-border/60",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "submit",
                        class: "px-5 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                        disabled: *is_saving.read() || url.read().trim().is_empty(),
                        if *is_saving.read() {
                            "Saving..."
                        } else if is_edit {
                            "Save Changes"
                        } else {
                            "Save Link"
                        }
                    }
                }
            }
        }
    }
}
