//! Wiki New / Edit / Fork Studio Composer (`/wiki/new?:edit&:fork&:topic`)
//!
//! Defaults to **Djot** (current NIP-54 spec, `["m", "text/vnd.djot"]`) with a
//! clean `Djot | AsciiDoc` segmented toggle (auto-selecting the existing
//! document format on `?edit=` or `?fork=`), crash-safe `LocalDraftStore`
//! autosave, optional NIP-37 encrypted cloud draft sync (`kind 31234`),
//! `NostrPublishOptionsBar`, `ComposerTagChips`, and live unified preview.
use crate::components::composer::{
    ComposerCard, ComposerDraftBadge, ComposerField, ComposerSegmentedControl, ComposerShell,
    ComposerTagChips, ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar,
    SegmentedOption,
};
use crate::components::icons::{
    BookOpenIcon, BookmarkIcon, FileTextIcon, Link2Icon, Repeat2Icon,
};
use crate::components::{
    AsciiDocContent, BookPickerModal, BookSelection, CitationPickerModal, CitationSelection,
    WikilinksList,
};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::stores::content::draft_store;
use crate::stores::content::local_draft_store::{Draft, LocalDraftStore};
use crate::stores::wiki_store::{self, WikiPublishParams};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip54::{normalize_wiki_dtag, KIND_WIKI_ARTICLE};
use crate::utils::parsing::asciidoc::{detect_content_format_for_event, ContentFormat};
use dioxus::events::{KeyboardData, MouseData};
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct WikiLocalDraft {
    title: String,
    identifier: String,
    summary: String,
    content: String,
    topics: Vec<String>,
    format: String,
    saved_at: u64,
}

impl Draft for WikiLocalDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

const WIKI_DRAFT_STORE: LocalDraftStore<WikiLocalDraft> = LocalDraftStore::new("wiki_draft");

fn format_from_key(key: &str) -> ContentFormat {
    match key {
        "asciidoc" => ContentFormat::AsciiDoc,
        _ => ContentFormat::Djot,
    }
}

fn format_to_key(fmt: ContentFormat) -> &'static str {
    match fmt {
        ContentFormat::AsciiDoc => "asciidoc",
        ContentFormat::Djot | ContentFormat::Markdown => "djot",
    }
}

/// Wiki page studio composer (Create, Edit `?edit=<naddr>`, Fork `?fork=<naddr>`, or Seed `?topic=<slug>`).
#[component]
pub fn WikiNew(
    #[props(default)] edit: Option<String>,
    #[props(default)] fork: Option<String>,
    #[props(default)] topic: Option<String>,
) -> Element {
    let nav = use_navigator();
    let is_editing = edit.as_ref().is_some_and(|e| !e.trim().is_empty());
    let is_forking = !is_editing && fork.as_ref().is_some_and(|f| !f.trim().is_empty());

    let account_key = auth_store::get_pubkey().unwrap_or_else(|| "anon".to_string());
    let draft_scope = edit
        .as_deref()
        .or(fork.as_deref())
        .or(topic.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("new")
        .to_string();

    let mut title = use_signal(String::new);
    let mut identifier = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut topics = use_signal(Vec::<String>::new);
    // Default to Djot per current NIP-54 spec!
    let mut selected_format = use_signal(|| ContentFormat::Djot);
    let mut fork_source = use_signal(|| None::<(String, String, Option<String>)>);
    let options = use_signal(NostrOptionsState::default);

    let mut auto_identifier = use_signal(move || !is_editing && !is_forking);
    let mut show_preview = use_signal(|| false);
    let mut saving = use_signal(|| false);
    let mut saving_draft = use_signal(|| false);
    let mut draft_badge = use_signal(|| None::<ComposerDraftBadge>);
    let mut error = use_signal(|| None::<String>);
    let mut hydrated = use_signal(|| false);

    let mut show_citation_picker = use_signal(|| false);
    let mut show_book_picker = use_signal(|| false);
    let mut selection_range = use_signal(|| None::<(usize, usize)>);
    let selection_sync_guard = use_stale_guard();
    let mut inline_trigger_prefix = use_signal(String::new);
    let hydrate_guard = use_stale_guard();

    // Hydrate from `?edit=`, `?fork=`, `?topic=`, or crash-safe local draft.
    let edit_for_eff = edit.clone();
    let fork_for_eff = fork.clone();
    let topic_for_eff = topic.clone();
    let acc_for_restore = account_key.clone();
    let scope_for_restore = draft_scope.clone();
    use_effect(move || {
        if *hydrated.peek() {
            return;
        }
        let target_naddr = edit_for_eff
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| (s.to_string(), false))
            .or_else(|| {
                fork_for_eff
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| (s.to_string(), true))
            });

        if let Some((addr, as_fork)) = target_naddr {
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                return;
            }
            let token = hydrate_guard.bump();
            spawn(async move {
                match wiki_store::fetch_wiki_page_by_naddr(&addr).await {
                    Ok(Some(page)) => {
                        if hydrate_guard.is_stale(token) {
                            return;
                        }
                        title.set(page.article.title.clone());
                        identifier.set(page.article.identifier.clone());
                        auto_identifier.set(false);
                        summary.set(page.article.summary.clone().unwrap_or_default());
                        content.set(page.event.content.clone());
                        topics.set(page.article.topics.clone());
                        // Auto-select existing document format so editing/forking never mixes syntax!
                        let existing_fmt = detect_content_format_for_event(
                            &page.event.content,
                            Some(KIND_WIKI_ARTICLE),
                            page.article.mime_type.as_ref().map(|m| m.standard.as_str()),
                            Some(page.event.created_at.as_secs()),
                        );
                        selected_format.set(match existing_fmt {
                            ContentFormat::AsciiDoc => ContentFormat::AsciiDoc,
                            ContentFormat::Djot | ContentFormat::Markdown => ContentFormat::Djot,
                        });
                        if as_fork {
                            fork_source.set(Some((
                                page.a_tag.clone(),
                                page.event.id.to_hex(),
                                page.seen_on.first().cloned(),
                            )));
                        } else if let Some(ref fref) = page.article.fork_ref
                            && let Some(ref addr) = fref.address
                        {
                            fork_source.set(Some((
                                addr.clone(),
                                fref.event_id.clone().unwrap_or_default(),
                                fref.relay_hint.clone(),
                            )));
                        }
                        hydrated.set(true);
                    }
                    Ok(None) => {
                        if !hydrate_guard.is_stale(token) {
                            error.set(Some("Could not load source wiki page from relays.".to_string()));
                            hydrated.set(true);
                        }
                    }
                    Err(e) => {
                        if !hydrate_guard.is_stale(token) {
                            error.set(Some(format!("Failed to load wiki page: {e}")));
                            hydrated.set(true);
                        }
                    }
                }
            });
            return;
        }

        if let Some(ref seed_topic) = topic_for_eff
            && !seed_topic.trim().is_empty()
        {
            let norm = normalize_wiki_dtag(seed_topic);
            let pretty = norm
                .split('-')
                .map(|w| {
                    let mut chars = w.chars();
                    match chars.next() {
                        None => String::new(),
                        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            title.set(pretty);
            identifier.set(norm);
            auto_identifier.set(false);
        }

        if let Some(saved) = WIKI_DRAFT_STORE.read(&[&acc_for_restore, &scope_for_restore]) {
            if !saved.title.is_empty() {
                title.set(saved.title);
            }
            if !saved.identifier.is_empty() {
                identifier.set(saved.identifier);
                auto_identifier.set(false);
            }
            summary.set(saved.summary);
            content.set(saved.content);
            topics.set(saved.topics);
            selected_format.set(format_from_key(&saved.format));
            draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft".to_string())));
        }
        hydrated.set(true);
    });

    // Crash-safe local autosave.
    let acc_for_save = account_key.clone();
    let scope_for_save = draft_scope.clone();
    use_effect(move || {
        let t = title.read().clone();
        let id = identifier.read().clone();
        let s = summary.read().clone();
        let c = content.read().clone();
        let tps = topics.read().clone();
        let fmt = *selected_format.read();
        if !*hydrated.peek() {
            return;
        }
        if t.trim().is_empty() && c.trim().is_empty() {
            WIKI_DRAFT_STORE.clear(&[&acc_for_save, &scope_for_save]);
            return;
        }
        WIKI_DRAFT_STORE.save(
            &[&acc_for_save, &scope_for_save],
            &WikiLocalDraft {
                title: t,
                identifier: id,
                summary: s,
                content: c,
                topics: tps,
                format: format_to_key(fmt).to_string(),
                saved_at: crate::platform::timestamp::now_secs(),
            },
        );
    });

    let content_hash = use_memo(move || {
        let t = title.read();
        let id = identifier.read();
        let s = summary.read();
        let c = content.read();
        let tps = topics.read().join(",");
        calculate_multi_hash(&[&t, &id, &s, &c, &tps])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        if *auto_identifier.read() {
            let normalized = normalize_wiki_dtag(&title.read());
            identifier.set(normalized);
        }
    });

    let handle_content_change = move |e: Event<FormData>| {
        let value = e.value();
        let value_len = value.len();
        content.set(value.clone());
        // Track end-of-input as fallback selection when click/keyup hasn't synced yet.
        if selection_range.peek().is_none() {
            selection_range.set(Some((value_len, value_len)));
        }
        // Fix double-colon triggers (`[[citation::` and `[[book::`) while tolerating single colon.
        if value.ends_with("[[citation::") {
            inline_trigger_prefix.set("[[citation::".to_string());
            show_citation_picker.set(true);
        } else if value.ends_with("[[citation:") {
            inline_trigger_prefix.set("[[citation:".to_string());
            show_citation_picker.set(true);
        } else if value.ends_with("[[book::") {
            inline_trigger_prefix.set("[[book::".to_string());
            show_book_picker.set(true);
        } else if value.ends_with("[[book:") {
            inline_trigger_prefix.set("[[book:".to_string());
            show_book_picker.set(true);
        }
    };

    let sync_cursor_now = move || {
        let stamp = selection_sync_guard.bump();
        spawn(async move {
            let text = content.peek().clone();
            if let Some(range) =
                crate::platform::editor_dom::read_selection_range("wiki-content-editor", &text)
                    .await
                && !selection_sync_guard.is_stale(stamp)
            {
                selection_range.set(Some(range));
            }
        });
    };

    let sync_cursor_click = move |_: Event<MouseData>| {
        sync_cursor_now();
    };

    let sync_cursor_keyup = move |_: Event<KeyboardData>| {
        sync_cursor_now();
    };

    let insert_at_cursor = move |text: &str| {
        let insert_text = text.to_string();
        let fallback_range = *selection_range.peek();
        spawn(async move {
            let current = content.peek().clone();
            let (raw_start, raw_end) =
                match crate::platform::editor_dom::read_selection_range("wiki-content-editor", &current).await {
                    Some(range) => range,
                    None => fallback_range.unwrap_or((current.len(), current.len())),
                };
            let prefix = inline_trigger_prefix.peek().clone();
            let (adjusted_content, adjusted_start, adjusted_end) =
                if !prefix.is_empty() && current.ends_with(&prefix) {
                    let new_content = current[..current.len() - prefix.len()].to_string();
                    let new_len = new_content.len();
                    inline_trigger_prefix.set(String::new());
                    (
                        new_content,
                        raw_start.saturating_sub(prefix.len()).min(new_len),
                        raw_end.saturating_sub(prefix.len()).min(new_len),
                    )
                } else {
                    (current, raw_start, raw_end)
                };
            let safe_start = adjusted_content
                .floor_char_boundary(adjusted_start.min(adjusted_content.len()));
            let safe_end =
                adjusted_content.floor_char_boundary(adjusted_end.min(adjusted_content.len()));
            let (s, e) = if safe_start <= safe_end {
                (safe_start, safe_end)
            } else {
                (safe_end, safe_start)
            };
            let new_content = format!(
                "{}{}{}",
                &adjusted_content[..s],
                insert_text,
                &adjusted_content[e..]
            );
            let new_cursor = s + insert_text.len();
            content.set(new_content.clone());
            selection_range.set(Some((new_cursor, new_cursor)));
            crate::platform::timer::sleep_ms(10).await;
            crate::platform::editor_dom::write_value_and_caret(
                "wiki-content-editor",
                &new_content,
                new_cursor,
            )
            .await;
        });
    };

    let handle_citation_selected = move |selection: CitationSelection| {
        insert_at_cursor(&selection.markup);
    };
    let handle_book_selected = move |selection: BookSelection| {
        insert_at_cursor(&selection.markup);
    };

    // Save encrypted NIP-37 cloud draft (`kind 31234` targeting `kind 30818`).
    let handle_save_nip37_draft = move |_| {
        if *saving_draft.peek() {
            return;
        }
        let t = title.peek().trim().to_string();
        let id = {
            let cur = normalize_wiki_dtag(&identifier.peek());
            if cur.is_empty() {
                format!("wiki-draft-{}", crate::platform::timestamp::now_secs())
            } else {
                cur
            }
        };
        let s = summary.peek().trim().to_string();
        let c = content.peek().clone();
        let tps = topics.peek().clone();
        let fmt = *selected_format.peek();
        if t.is_empty() && c.trim().is_empty() {
            return;
        }
        saving_draft.set(true);
        draft_badge.set(Some(ComposerDraftBadge::Saving));
        spawn(async move {
            let pubkey = auth_store::get_pubkey().unwrap_or_default();
            let mut tags = vec![
                vec!["d".to_string(), id.clone()],
                vec!["title".to_string(), t],
                vec!["m".to_string(), fmt.mime_type().to_string()],
            ];
            if !s.is_empty() {
                tags.push(vec!["summary".to_string(), s]);
            }
            for topic in tps {
                tags.push(vec!["t".to_string(), topic]);
            }
            let payload = serde_json::json!({
                "kind": KIND_WIKI_ARTICLE,
                "pubkey": pubkey,
                "created_at": crate::platform::timestamp::now_secs(),
                "content": c,
                "tags": tags,
            });
            match draft_store::save_generic_draft(KIND_WIKI_ARTICLE, &id, &payload.to_string())
                .await
            {
                Ok(_) => {
                    draft_badge.set(Some(ComposerDraftBadge::Saved("NIP-37 synced".to_string())));
                }
                Err(e) => {
                    error.set(Some(format!("Could not sync NIP-37 draft: {e}")));
                    draft_badge.set(Some(ComposerDraftBadge::Dirty));
                }
            }
            saving_draft.set(false);
        });
    };

    let acc_for_pub = account_key.clone();
    let scope_for_pub = draft_scope.clone();
    let handle_submit = use_callback(move |_: ()| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            error.set(Some("Client not initialized yet".to_string()));
            return;
        }
        let title_val = title.read().trim().to_string();
        let identifier_val = normalize_wiki_dtag(&identifier.read());
        let summary_val = summary.read().trim().to_string();
        let content_val = content.read().clone();
        let topics_val = topics.read().clone();
        let fmt = *selected_format.read();
        let fork_val = fork_source.read().clone();
        let publish_opts = options.read().to_publish_options();

        if title_val.is_empty() {
            error.set(Some("Title is required".to_string()));
            return;
        }
        if identifier_val.is_empty() {
            error.set(Some("Identifier is required".to_string()));
            return;
        }
        if content_val.trim().is_empty() {
            error.set(Some("Content is required".to_string()));
            return;
        }

        let acc = acc_for_pub.clone();
        let scope = scope_for_pub.clone();
        spawn(async move {
            saving.set(true);
            error.set(None);
            match wiki_store::publish_wiki_page_full(WikiPublishParams {
                title: title_val,
                content: content_val,
                identifier: Some(identifier_val),
                summary: if summary_val.is_empty() {
                    None
                } else {
                    Some(summary_val)
                },
                topics: topics_val,
                format: Some(fmt),
                fork_source: fork_val,
                defer_target: None,
                publish_options: Some(publish_opts),
            })
            .await
            {
                Ok(published) => {
                    WIKI_DRAFT_STORE.clear(&[&acc, &scope]);
                    unsaved.mark_saved(*content_hash.peek());
                    saving.set(false);
                    nav.push(crate::route_paths::wiki_detail(&(published.npub), &(published.identifier)));
                }
                Err(e) => {
                    error.set(Some(e));
                    saving.set(false);
                }
            }
        });
    });

    let current_fmt = *selected_format.read();
    let can_publish = !title.read().trim().is_empty()
        && !normalize_wiki_dtag(&identifier.read()).is_empty()
        && !content.read().trim().is_empty()
        && !*saving.read()
        && *nostr_client::HAS_SIGNER.read();

    let preview_tags = use_memo(move || {
        let mut tags = Vec::new();
        let norm_id = normalize_wiki_dtag(&identifier.read());
        if !norm_id.is_empty() {
            tags.push(vec!["d".to_string(), norm_id]);
        }
        let t = title.read();
        if !t.trim().is_empty() {
            tags.push(vec!["title".to_string(), t.trim().to_string()]);
        }
        let fmt = *selected_format.read();
        tags.push(vec!["m".to_string(), fmt.mime_type().to_string()]);
        tags.push(vec!["M".to_string(), "article/wiki/replaceable".to_string()]);
        for topic in topics.read().iter() {
            tags.push(vec!["t".to_string(), topic.clone()]);
        }
        tags
    });

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::BookClosedIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::BookClosedIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-indigo-500"),
            title: if is_editing {
                "Edit Wiki Page".to_string()
            } else if is_forking {
                "Fork Wiki Page".to_string()
            } else {
                "Create Wiki Page".to_string()
            },
            subtitle: Some(format!("NIP-54 · Kind 30818 · {} + wikilinks", current_fmt.label())),
            width: ComposerWidth::Studio,
            // Omit custom `on_back` so ComposerShell enforces its built-in unsaved-changes guard!
            back_route: Some(crate::route_paths::wiki_home().into()),
            submit_label: if is_editing {
                "Update Page".to_string()
            } else if is_forking {
                "Publish Fork".to_string()
            } else {
                "Publish Page".to_string()
            },
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *saving.read(),
            on_submit: handle_submit,
            draft_badge: draft_badge.read().clone(),
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            header_actions: Some(rsx! {
                button {
                    r#type: "button",
                    disabled: *saving_draft.read() || (title.read().trim().is_empty() && content.read().trim().is_empty()),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent disabled:opacity-50 transition cursor-pointer",
                    onclick: handle_save_nip37_draft,
                    FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                    span { class: "hidden sm:inline", "Save Draft" }
                }
                ComposerSegmentedControl {
                    compact: true,
                    options: vec![
                        SegmentedOption::new("edit", "Write"),
                        SegmentedOption::new("preview", "Preview"),
                    ],
                    value: if *show_preview.read() { "preview".to_string() } else { "edit".to_string() },
                    on_change: move |v: String| show_preview.set(v == "preview"),
                }
            }),

            if is_forking && fork_source.read().is_some() {
                div { class: "rounded-2xl bg-primary/8 border border-primary/20 px-4 py-3 flex items-center gap-2.5 text-sm text-foreground",
                    Repeat2Icon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    span { "Publishing this fork will include NIP-54 fork attribution tags so you can propose a merge back to the original author." }
                }
            }

            if *show_preview.read() {
                ComposerCard {
                    h1 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold text-foreground",
                        if title.read().is_empty() { "Untitled Page" } else { "{title}" }
                    }
                    if !summary.read().is_empty() {
                        p { class: "text-sm text-muted-foreground mt-1", "{summary}" }
                    }
                    div { class: "border-t border-border/70 pt-4 mt-4",
                        AsciiDocContent {
                            content: content.read().clone(),
                            format: Some(current_fmt),
                            event_kind: Some(KIND_WIKI_ARTICLE),
                            enable_wikilinks: true,
                            enable_book_links: true,
                            enable_citations: true,
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Page Metadata".to_string()),
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                        ComposerField { label: "Title".to_string(), required: true,
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                                placeholder: "e.g., Bitcoin, NIP-54, Nostr Relays",
                                value: "{title}",
                                oninput: move |e| title.set(e.value()),
                            }
                        }
                        ComposerField {
                            label: "Topic Identifier (d-tag)".to_string(),
                            required: true,
                            helper: Some("Normalized slug preserving digits & Unicode (e.g. nip-54).".to_string()),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                                placeholder: "e.g., nip-54",
                                value: "{identifier}",
                                oninput: move |e| {
                                    auto_identifier.set(false);
                                    identifier.set(e.value());
                                },
                            }
                        }
                    }
                    ComposerField { label: "Summary (optional)".to_string(),
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                            placeholder: "Brief one-sentence overview of this topic...",
                            value: "{summary}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }
                    ComposerField {
                        label: "Topics (#t tags)".to_string(),
                        helper: Some("Categorize this page so readers can discover it under Wiki Topics.".to_string()),
                        ComposerTagChips {
                            tags: topics,
                            placeholder: "Add topic and press Enter (e.g. bitcoin, nostr, protocol)…".to_string(),
                            suggestions: vec![
                                "nostr".to_string(),
                                "bitcoin".to_string(),
                                "protocol".to_string(),
                                "cryptography".to_string(),
                            ],
                        }
                    }
                }

                ComposerCard {
                    div { class: "flex items-center justify-between gap-3 flex-wrap pb-3 border-b border-border/60",
                        div { class: "flex items-center gap-2",
                            span { class: "text-sm font-semibold text-foreground", "Markup Format" }
                            ComposerSegmentedControl {
                                compact: true,
                                options: vec![
                                    SegmentedOption::new("djot", "Djot"),
                                    SegmentedOption::new("asciidoc", "AsciiDoc"),
                                ],
                                value: format_to_key(current_fmt).to_string(),
                                on_change: move |v: String| selected_format.set(format_from_key(&v)),
                            }
                        }
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium rounded-full bg-muted/70 text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    let snippet = if *selected_format.peek() == ContentFormat::Djot {
                                        "[Topic][]"
                                    } else {
                                        "[[Topic]]"
                                    };
                                    insert_at_cursor(snippet);
                                },
                                Link2Icon { class: "w-3.5 h-3.5".to_string() }
                                "Wikilink"
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium rounded-full bg-muted/70 text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_citation_picker.set(true),
                                BookmarkIcon { class: "w-3.5 h-3.5".to_string() }
                                "Citation"
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium rounded-full bg-muted/70 text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_book_picker.set(true),
                                BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                                "Book Link"
                            }
                        }
                    }

                    ComposerField {
                        label: format!("Content ({})", current_fmt.label()),
                        required: true,
                        helper: Some(if current_fmt == ContentFormat::Djot {
                            "Djot syntax (NIP-54 default): # Heading, *bold*, _italic_, [Topic][] or [display][Target] wikilinks, [[citation::...]], [[book::...]].".to_string()
                        } else {
                            "AsciiDoc syntax: == Heading, *bold*, _italic_, [[Topic]] or [[Target|display]] wikilinks, [[citation::...]], [[book::...]].".to_string()
                        }),
                        textarea {
                            id: "wiki-content-editor",
                            class: "w-full min-h-[380px] px-3.5 py-3 bg-background border border-border rounded-xl text-sm font-mono leading-relaxed focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y transition",
                            placeholder: if current_fmt == ContentFormat::Djot {
                                "# Overview\n\nWrite your article in Djot. Link other pages with [Bitcoin][] or [Nostr protocol][nostr]..."
                            } else {
                                "== Overview\n\nWrite your article in AsciiDoc. Link other pages with [[Bitcoin]] or [[nostr|Nostr protocol]]..."
                            },
                            value: "{content}",
                            oninput: handle_content_change,
                            onclick: sync_cursor_click,
                            onkeyup: sync_cursor_keyup,
                        }
                    }

                    WikilinksList { content: content.read().clone() }
                }

                NostrPublishOptionsBar {
                    state: options,
                    caps: NostrOptionsCaps::LONGFORM,
                    event_kind: KIND_WIKI_ARTICLE,
                    preview_tags: preview_tags(),
                }
            }

            if *show_citation_picker.read() {
                CitationPickerModal {
                    show: show_citation_picker,
                    on_select: handle_citation_selected,
                }
            }
            if *show_book_picker.read() {
                BookPickerModal {
                    show: show_book_picker,
                    on_select: handle_book_selected,
                }
            }
        }
    }
}
