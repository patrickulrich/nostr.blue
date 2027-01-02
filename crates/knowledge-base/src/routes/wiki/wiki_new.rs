//! Wiki New / Edit / Fork Studio Composer (`/wiki/new?:edit&:fork&:topic`)
//!
//! Defaults to **Djot** (current NIP-54 spec, `["m", "text/vnd.djot"]`) with a
//! clean `Djot | AsciiDoc` segmented toggle (auto-selecting the existing
//! document format on `?edit=` or `?fork=`), crash-safe `LocalDraftStore`
//! autosave, optional NIP-37 encrypted cloud draft sync (`kind 31234`),
//! `NostrPublishOptionsBar`, `ComposerTagChips`, and live unified preview.
use nostrblue_protocol::CompactSortExt;
use crate::components::composer::{
    ComposerCard, ComposerDraftBadge, ComposerField, ComposerSegmentedControl, ComposerShell,
    ComposerTagChips, ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar,
    SegmentedOption,
};
use crate::components::icons::{
    BookOpenIcon, BookmarkIcon, CloudIcon, FileTextIcon, Link2Icon, RefreshIcon, Repeat2Icon,
    SpinnerIcon, TrashIcon,
};
use crate::components::{
    AsciiDocContent, BookPickerModal, BookSelection, CitationPickerModal, CitationSelection,
    ImageInsertData, ImageUploadDialog, MarkdownEditor, MentionSelection, Modal, ModalSize,
    NostrMentionDialog, WikilinksList,
};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::stores::content::draft_store;
use crate::stores::content::local_draft_store::{Draft, LocalDraftStore};
use crate::stores::wiki_store::{self, WikiPublishParams};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip54::{normalize_wiki_dtag, KIND_WIKI_ARTICLE};
use crate::utils::parsing::asciidoc::{detect_content_format_for_event, ContentFormat};
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct WikiLocalDraft {
    title: String,
    identifier: String,
    summary: String,
    content: String,
    topics: Vec<String>,
    format: String,
    saved_at: u64,
}

impl WikiLocalDraft {
    fn fingerprint(&self) -> u64 {
        let topics_joined = self.topics.join(",");
        calculate_multi_hash(&[
            &self.title,
            &self.identifier,
            &self.summary,
            &self.content,
            &topics_joined,
            &self.format,
        ])
    }
}

impl Draft for WikiLocalDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

#[derive(Clone, Debug, PartialEq)]
struct WikiCloudDraft {
    identifier: String,
    title: String,
    summary: String,
    content: String,
    topics: Vec<String>,
    format: ContentFormat,
    updated_at: u64,
}

fn parse_wiki_cloud_draft(d_tag: &str, json: &str, updated_at: u64) -> Option<WikiCloudDraft> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let content = value
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let created_at = value
        .get("created_at")
        .and_then(|v| v.as_u64())
        .unwrap_or(updated_at);
    let mut identifier = String::new();
    let mut title = String::new();
    let mut summary = String::new();
    let mut topics = Vec::new();
    let mut mime: Option<String> = None;

    if let Some(tags) = value.get("tags").and_then(|v| v.as_array()) {
        for tag in tags {
            if let Some(arr) = tag.as_array()
                && arr.len() >= 2
            {
                let key = arr[0].as_str().unwrap_or("");
                let val = arr[1].as_str().unwrap_or("");
                match key {
                    "d" => identifier = val.to_string(),
                    "title" => title = val.to_string(),
                    "summary" => summary = val.to_string(),
                    "m" => mime = Some(val.to_string()),
                    "t" if !val.trim().is_empty() => topics.push(val.to_string()),
                    _ => {}
                }
            }
        }
    }
    if identifier.is_empty() {
        identifier = d_tag.to_string();
    }
    let format = match mime.as_deref() {
        Some(m) if m.contains("asciidoc") => ContentFormat::AsciiDoc,
        _ => ContentFormat::Djot,
    };
    Some(WikiCloudDraft {
        identifier,
        title,
        summary,
        content,
        topics,
        format,
        updated_at: updated_at.max(created_at),
    })
}

const WIKI_DRAFT_STORE: LocalDraftStore<WikiLocalDraft> = LocalDraftStore::new("wiki_draft");

#[derive(Clone, Debug, PartialEq, Eq)]
struct WikiComposerSession {
    pubkey: Option<String>,
    has_signer: bool,
    session_gen: u64,
}

fn wiki_draft_account_key(pubkey: Option<&str>) -> String {
    pubkey
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "anon".to_string())
}

fn should_reset_wiki_composer_on_session_change(
    prev: &WikiComposerSession,
    next: &WikiComposerSession,
) -> bool {
    let pubkey_changed = match (&prev.pubkey, &next.pubkey) {
        (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
        (None, None) => false,
        _ => true,
    };
    let signer_detached = prev.has_signer && !next.has_signer;
    let session_bumped = prev.session_gen != next.session_gen;
    pubkey_changed || signer_detached || session_bumped
}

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

fn format_wiki_book_insertion(markup: &str) -> String {
    let trimmed = markup.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("[[") && trimmed.ends_with("]]") {
        trimmed.to_string()
    } else {
        format!("[[{trimmed}]]")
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
    let mut pending_local_draft = use_signal(|| None::<WikiLocalDraft>);
    let mut remote_baseline_hash = use_signal(|| None::<u64>);

    let mut cloud_drafts = use_signal(Vec::<WikiCloudDraft>::new);
    let mut loading_cloud_drafts = use_signal(|| false);
    let mut show_cloud_drafts = use_signal(|| false);
    let mut active_cloud_draft_id = use_signal(|| None::<String>);
    let cloud_drafts_guard = use_stale_guard();

    let mut show_citation_picker = use_signal(|| false);
    let mut show_book_picker = use_signal(|| false);
    let mut show_inline_image_upload = use_signal(|| false);
    let mut show_mention_dialog = use_signal(|| false);
    let mut inline_trigger_prefix = use_signal(String::new);
    let mut last_seen_content = use_signal(String::new);
    let hydrate_guard = use_stale_guard();
    let mut active_scope = use_signal(|| draft_scope.clone());
    let mut last_route_props = use_signal(|| (edit.clone(), fork.clone(), topic.clone()));
    let mut last_session = use_signal(|| WikiComposerSession {
        pubkey: auth_store::AUTH_STATE.peek().pubkey.clone(),
        has_signer: *nostr_client::HAS_SIGNER.peek(),
        session_gen: auth_store::session_generation(),
    });

    // Reset form & hydration state if route props (`?edit=`, `?fork=`, `?topic=`) change in place.
    use_effect(use_reactive((&edit, &fork, &topic), move |(e_opt, f_opt, t_opt)| {
        let next_props = (e_opt, f_opt, t_opt);
        if *last_route_props.peek() == next_props {
            return;
        }
        let next_is_editing = next_props.0.as_ref().is_some_and(|e| !e.trim().is_empty());
        let next_is_forking = !next_is_editing
            && next_props.1.as_ref().is_some_and(|f| !f.trim().is_empty());
        let next_scope = next_props
            .0
            .as_deref()
            .or(next_props.1.as_deref())
            .or(next_props.2.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("new")
            .to_string();
        last_route_props.set(next_props);
        active_scope.set(next_scope);
        hydrate_guard.bump();
        pending_local_draft.set(None);
        remote_baseline_hash.set(None);
        active_cloud_draft_id.set(None);
        draft_badge.set(None);
        error.set(None);
        title.set(String::new());
        identifier.set(String::new());
        summary.set(String::new());
        content.set(String::new());
        topics.set(Vec::new());
        selected_format.set(ContentFormat::Djot);
        fork_source.set(None);
        auto_identifier.set(!next_is_editing && !next_is_forking);
        hydrated.set(false);
    }));

    // Reset all decrypted NIP-37 drafts, local draft prompts, and editor fields on
    // logout, signer detach, or in-place account switch so Account A's drafts never
    // leak into Account B or overwrite Account A's LocalDraftStore slot.
    use_effect(move || {
        let next = WikiComposerSession {
            pubkey: auth_store::AUTH_STATE.read().pubkey.clone(),
            has_signer: *nostr_client::HAS_SIGNER.read(),
            session_gen: auth_store::session_generation(),
        };
        let prev = last_session.peek().clone();
        if prev == next {
            return;
        }
        last_session.set(next.clone());
        if should_reset_wiki_composer_on_session_change(&prev, &next) {
            cloud_drafts_guard.bump();
            hydrate_guard.bump();
            cloud_drafts.set(Vec::new());
            loading_cloud_drafts.set(false);
            show_cloud_drafts.set(false);
            show_inline_image_upload.set(false);
            show_mention_dialog.set(false);
            inline_trigger_prefix.set(String::new());
            last_seen_content.set(String::new());
            active_cloud_draft_id.set(None);
            pending_local_draft.set(None);
            remote_baseline_hash.set(None);
            draft_badge.set(None);
            error.set(None);
            title.set(String::new());
            identifier.set(String::new());
            summary.set(String::new());
            content.set(String::new());
            topics.set(Vec::new());
            selected_format.set(ContentFormat::Djot);
            fork_source.set(None);
            let (ref cur_edit, ref cur_fork, _) = *last_route_props.peek();
            let cur_editing = cur_edit.as_ref().is_some_and(|e| !e.trim().is_empty());
            let cur_forking = !cur_editing
                && cur_fork.as_ref().is_some_and(|f| !f.trim().is_empty());
            auto_identifier.set(!cur_editing && !cur_forking);
            hydrated.set(false);
        }
    });

    // Load NIP-37 cloud drafts (`kind 31234`, `k = "30818"`) once signer & user relays are ready.
    let refresh_cloud_drafts = move || {
        if !*nostr_client::HAS_SIGNER.peek() {
            return;
        }
        let mut loading_cloud_drafts = loading_cloud_drafts;
        let mut cloud_drafts = cloud_drafts;
        let session_gen = auth_store::session_generation();
        let token = cloud_drafts_guard.bump();
        loading_cloud_drafts.set(true);
        spawn(async move {
            match draft_store::load_generic_drafts(KIND_WIKI_ARTICLE).await {
                Ok(raw) => {
                    if cloud_drafts_guard.is_stale(token)
                        || !auth_store::session_current(session_gen)
                        || !*nostr_client::HAS_SIGNER.peek()
                    {
                        return;
                    }
                    let mut parsed: Vec<WikiCloudDraft> = raw
                        .into_iter()
                        .filter_map(|(d_tag, json, ts)| parse_wiki_cloud_draft(&d_tag, &json, ts))
                        .collect();
                    parsed.sort_compact_by(|a, b| b.updated_at.cmp(&a.updated_at));
                    cloud_drafts.set(parsed);
                }
                Err(e) => {
                    log::warn!("Failed to load wiki NIP-37 drafts: {e}");
                }
            }
            if !cloud_drafts_guard.is_stale(token) && auth_store::session_current(session_gen) {
                loading_cloud_drafts.set(false);
            }
        });
    };

    use_effect(move || {
        let _pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !has_signer {
            cloud_drafts_guard.bump();
            cloud_drafts.set(Vec::new());
            active_cloud_draft_id.set(None);
            show_cloud_drafts.set(false);
            loading_cloud_drafts.set(false);
            return;
        }
        if !relays_ready {
            return;
        }
        refresh_cloud_drafts();
    });

    // Hydrate from `?edit=`, `?fork=`, `?topic=`, or crash-safe local draft.
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&edit, &fork, &topic, &client_init),
        move |(edit_for_eff, fork_for_eff, topic_for_eff, init)| {
            let current_acc = wiki_draft_account_key(auth_store::AUTH_STATE.read().pubkey.as_deref());
            if *hydrated.read() {
                return;
            }
            let scope_for_restore = active_scope.peek().clone();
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
                if !init {
                    return;
                }
                let session_gen = auth_store::session_generation();
                let token = hydrate_guard.bump();
                let acc = current_acc;
                let scope = scope_for_restore;
                spawn(async move {
                    // Read any crash-saved local draft BEFORE hydration finishes so autosave
                    // can never clobber it with initial/remote state.
                    let saved_local = WIKI_DRAFT_STORE.read(&[&acc, &scope]);
                    match wiki_store::fetch_wiki_page_by_naddr(&addr).await {
                        Ok(Some(page)) => {
                            if hydrate_guard.is_stale(token) || !auth_store::session_current(session_gen) {
                                return;
                            }
                            let remote_title = page.article.title.clone();
                            let remote_id = page.article.identifier.clone();
                            let remote_summary = page.article.summary.clone().unwrap_or_default();
                            let remote_content = page.event.content.clone();
                            let remote_topics = page.article.topics.clone();
                            // Auto-select existing document format so editing/forking never mixes syntax!
                            let existing_fmt = detect_content_format_for_event(
                                &page.event.content,
                                Some(KIND_WIKI_ARTICLE),
                                page.article.mime_type.as_ref().map(|m| m.standard.as_str()),
                                Some(page.event.created_at.as_secs()),
                            );
                            let remote_fmt = match existing_fmt {
                                ContentFormat::AsciiDoc => ContentFormat::AsciiDoc,
                                ContentFormat::Djot | ContentFormat::Markdown => ContentFormat::Djot,
                            };
                            let remote_fp = WikiLocalDraft {
                                title: remote_title.clone(),
                                identifier: remote_id.clone(),
                                summary: remote_summary.clone(),
                                content: remote_content.clone(),
                                topics: remote_topics.clone(),
                                format: format_to_key(remote_fmt).to_string(),
                                saved_at: 0,
                            }
                            .fingerprint();
                            remote_baseline_hash.set(Some(remote_fp));

                            auto_identifier.set(false);
                            title.set(remote_title);
                            identifier.set(remote_id);
                            summary.set(remote_summary);
                            content.set(remote_content);
                            topics.set(remote_topics);
                            selected_format.set(remote_fmt);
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
                            if let Some(saved) = saved_local
                                && (!saved.title.trim().is_empty() || !saved.content.trim().is_empty())
                                && saved.fingerprint() != remote_fp
                            {
                                pending_local_draft.set(Some(saved));
                            }
                            hydrated.set(true);
                        }
                        Ok(None) => {
                            if !hydrate_guard.is_stale(token) && auth_store::session_current(session_gen) {
                                error.set(Some("Could not load source wiki page from relays.".to_string()));
                                if let Some(saved) = saved_local {
                                    pending_local_draft.set(Some(saved));
                                }
                                hydrated.set(true);
                            }
                        }
                        Err(e) => {
                            if !hydrate_guard.is_stale(token) && auth_store::session_current(session_gen) {
                                error.set(Some(format!("Failed to load wiki page: {e}")));
                                if let Some(saved) = saved_local {
                                    pending_local_draft.set(Some(saved));
                                }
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
                auto_identifier.set(false);
                title.set(pretty);
                identifier.set(norm);
            }

            if let Some(saved) = WIKI_DRAFT_STORE.read(&[&current_acc, &scope_for_restore]) {
                if !saved.identifier.is_empty() {
                    auto_identifier.set(false);
                    identifier.set(saved.identifier);
                }
                if !saved.title.is_empty() {
                    title.set(saved.title);
                }
                summary.set(saved.summary);
                content.set(saved.content);
                topics.set(saved.topics);
                selected_format.set(format_from_key(&saved.format));
                draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft".to_string())));
            }
            hydrated.set(true);
        },
    ));

    // Crash-safe local autosave (strictly gated on completed hydration and no pending restore prompt).
    use_effect(move || {
        let current_acc = wiki_draft_account_key(auth_store::AUTH_STATE.read().pubkey.as_deref());
        let scope_for_save = active_scope.read().clone();
        let is_hydrated = *hydrated.read();
        let has_pending_prompt = pending_local_draft.read().is_some();
        let t = title.read().clone();
        let id = identifier.read().clone();
        let s = summary.read().clone();
        let c = content.read().clone();
        let tps = topics.read().clone();
        let fmt = *selected_format.read();
        let baseline = *remote_baseline_hash.read();
        if !is_hydrated || has_pending_prompt {
            return;
        }
        if t.trim().is_empty() && c.trim().is_empty() {
            WIKI_DRAFT_STORE.clear(&[&current_acc, &scope_for_save]);
            return;
        }
        let snapshot = WikiLocalDraft {
            title: t,
            identifier: id,
            summary: s,
            content: c,
            topics: tps,
            format: format_to_key(fmt).to_string(),
            saved_at: crate::platform::timestamp::now_secs(),
        };
        // Avoid overwriting or creating an autosave when an `?edit=`/`?fork=` page is still unmodified.
        if baseline.is_some_and(|h| h == snapshot.fingerprint()) {
            return;
        }
        WIKI_DRAFT_STORE.save(&[&current_acc, &scope_for_save], &snapshot);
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

    // Detect inline `[[citation::` / `[[book::` triggers as the author types inside MarkdownEditor.
    use_effect(move || {
        let value = content.read().clone();
        let prev = last_seen_content.peek().clone();
        last_seen_content.set(value.clone());
        if !*hydrated.peek() || value.len() <= prev.len() || value.len() - prev.len() > 2 {
            return;
        }
        if value.ends_with("[[citation::") && !prev.ends_with("[[citation::") {
            inline_trigger_prefix.set("[[citation::".to_string());
            show_citation_picker.set(true);
        } else if value.ends_with("[[citation:") && !prev.ends_with("[[citation:") {
            inline_trigger_prefix.set("[[citation:".to_string());
            show_citation_picker.set(true);
        } else if value.ends_with("[[book::") && !prev.ends_with("[[book::") {
            inline_trigger_prefix.set("[[book::".to_string());
            show_book_picker.set(true);
        } else if value.ends_with("[[book:") && !prev.ends_with("[[book:") {
            inline_trigger_prefix.set("[[book:".to_string());
            show_book_picker.set(true);
        }
    });

    let insert_at_cursor = move |text: &str| {
        let insert_text = text.to_string();
        if insert_text.is_empty() {
            return;
        }
        spawn(async move {
            let current = content.peek().clone();
            let (raw_start, raw_end) = match crate::platform::editor_dom::read_selection_range(
                "wiki-content-editor",
                &current,
            )
            .await
            {
                Some(range) => range,
                None => (current.len(), current.len()),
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
        let formatted = format_wiki_book_insertion(&selection.markup);
        insert_at_cursor(&formatted);
    };
    let handle_mention_select = move |selection: MentionSelection| {
        crate::components::markdown_editor::insert_at_cursor(
            &mut content.clone(),
            "wiki-content-editor",
            &format!(" {} ", selection.uri),
        );
        show_mention_dialog.set(false);
    };
    let handle_inline_image_uploaded = move |data: ImageInsertData| {
        crate::components::markdown_editor::insert_at_cursor(
            &mut content.clone(),
            "wiki-content-editor",
            &data.to_markdown(),
        );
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
        let session_gen = auth_store::session_generation();
        saving_draft.set(true);
        draft_badge.set(Some(ComposerDraftBadge::Saving));
        spawn(async move {
            let pubkey = auth_store::get_pubkey().unwrap_or_default();
            let now = crate::platform::timestamp::now_secs();
            let mut tags = vec![
                vec!["d".to_string(), id.clone()],
                vec!["title".to_string(), t.clone()],
                vec!["m".to_string(), fmt.mime_type().to_string()],
            ];
            if !s.is_empty() {
                tags.push(vec!["summary".to_string(), s.clone()]);
            }
            for topic in &tps {
                tags.push(vec!["t".to_string(), topic.clone()]);
            }
            let payload = serde_json::json!({
                "kind": KIND_WIKI_ARTICLE,
                "pubkey": pubkey,
                "created_at": now,
                "content": &c,
                "tags": tags,
            });
            match draft_store::save_generic_draft(KIND_WIKI_ARTICLE, &id, &payload.to_string())
                .await
            {
                Ok(_) => {
                    if !auth_store::session_current(session_gen) {
                        saving_draft.set(false);
                        return;
                    }
                    active_cloud_draft_id.set(Some(id.clone()));
                    let saved_entry = WikiCloudDraft {
                        identifier: id.clone(),
                        title: t,
                        summary: s,
                        content: c,
                        topics: tps,
                        format: fmt,
                        updated_at: now,
                    };
                    let mut list = cloud_drafts.write();
                    list.retain(|d| d.identifier != id);
                    list.insert(0, saved_entry);
                    drop(list);
                    draft_badge.set(Some(ComposerDraftBadge::Saved("NIP-37 synced".to_string())));
                }
                Err(e) => {
                    if auth_store::session_current(session_gen) {
                        error.set(Some(format!("Could not sync NIP-37 draft: {e}")));
                        draft_badge.set(Some(ComposerDraftBadge::Dirty));
                    }
                }
            }
            saving_draft.set(false);
        });
    };

    let handle_submit = use_callback(move |_: ()| {
        if !*nostr_client::CLIENT_INITIALIZED.peek() {
            error.set(Some("Client not initialized yet".to_string()));
            return;
        }
        let title_val = title.peek().trim().to_string();
        let identifier_val = normalize_wiki_dtag(&identifier.peek());
        let summary_val = summary.peek().trim().to_string();
        let content_val = content.peek().clone();
        let topics_val = topics.peek().clone();
        let fmt = *selected_format.peek();
        let fork_val = fork_source.peek().clone();
        let publish_opts = options.peek().to_publish_options();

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

        let acc = wiki_draft_account_key(auth_store::get_pubkey().as_deref());
        let session_gen = auth_store::session_generation();
        let scope = active_scope.peek().clone();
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
                    if auth_store::session_current(session_gen) {
                        let cloud_id_opt = active_cloud_draft_id.peek().clone();
                        if let Some(cloud_id) = cloud_id_opt {
                            let _ = draft_store::delete_generic_draft(KIND_WIKI_ARTICLE, &cloud_id).await;
                        }
                        unsaved.mark_saved(*content_hash.peek());
                        saving.set(false);
                        nav.push(crate::route_paths::wiki_detail(&(published.npub), &(published.identifier)));
                    } else {
                        saving.set(false);
                    }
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
                if *nostr_client::HAS_SIGNER.read() {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-foreground hover:bg-accent transition cursor-pointer",
                        title: "Load or manage encrypted NIP-37 cloud drafts",
                        onclick: move |_| show_cloud_drafts.set(true),
                        CloudIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "hidden sm:inline",
                            {
                                let count = cloud_drafts.read().len();
                                if count > 0 {
                                    format!("Drafts ({count})")
                                } else {
                                    "Drafts".to_string()
                                }
                            }
                        }
                    }
                }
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

            if let Some(saved_draft) = pending_local_draft.read().clone() {
                {
                    let scope_discard = draft_scope.clone();
                    let draft_to_apply = saved_draft.clone();
                    rsx! {
                        div { class: "rounded-2xl bg-amber-500/10 border border-amber-500/30 px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-sm",
                            div { class: "space-y-0.5 min-w-0",
                                p { class: "font-semibold text-foreground", "Unsaved local autosave found" }
                                p { class: "text-xs text-muted-foreground",
                                    "You have newer unsaved edits stored locally for this page."
                                }
                            }
                            div { class: "flex items-center gap-2 shrink-0",
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                    onclick: move |_| {
                                        if !is_editing && !draft_to_apply.identifier.is_empty() {
                                            auto_identifier.set(false);
                                            identifier.set(draft_to_apply.identifier.clone());
                                        }
                                        title.set(draft_to_apply.title.clone());
                                        summary.set(draft_to_apply.summary.clone());
                                        content.set(draft_to_apply.content.clone());
                                        topics.set(draft_to_apply.topics.clone());
                                        selected_format.set(format_from_key(&draft_to_apply.format));
                                        pending_local_draft.set(None);
                                        draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft restored".to_string())));
                                    },
                                    "Restore Draft"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        let acc_discard = wiki_draft_account_key(auth_store::get_pubkey().as_deref());
                                        WIKI_DRAFT_STORE.clear(&[&acc_discard, &scope_discard]);
                                        pending_local_draft.set(None);
                                        draft_badge.set(None);
                                    },
                                    "Discard"
                                }
                            }
                        }
                    }
                }
            }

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
                            helper: Some(if is_editing {
                                "Locked while editing so updates target the existing wiki coordinate.".to_string()
                            } else {
                                "Normalized slug preserving digits & Unicode (e.g. nip-54).".to_string()
                            }),
                            input {
                                r#type: "text",
                                disabled: is_editing,
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 disabled:opacity-60 disabled:cursor-not-allowed transition",
                                placeholder: "e.g., nip-54",
                                value: "{identifier}",
                                oninput: move |e| {
                                    if !is_editing {
                                        auto_identifier.set(false);
                                        identifier.set(e.value());
                                    }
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
                        div { style: "height: 500px;",
                            MarkdownEditor {
                                content,
                                min_height: 500,
                                placeholder: if current_fmt == ContentFormat::Djot {
                                    "# Overview\n\nWrite your article in Djot. Link other pages with [Bitcoin][] or [Nostr protocol][nostr]...".to_string()
                                } else {
                                    "== Overview\n\nWrite your article in AsciiDoc. Link other pages with [[Bitcoin]] or [[nostr|Nostr protocol]]...".to_string()
                                },
                                show_toolbar: true,
                                textarea_id: Some("wiki-content-editor".to_string()),
                                on_image_upload_request: move |_| {
                                    show_inline_image_upload.set(true);
                                },
                                on_mention_request: move |_| {
                                    show_mention_dialog.set(true);
                                },
                            }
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
            NostrMentionDialog { open: show_mention_dialog, on_select: handle_mention_select }
            ImageUploadDialog {
                open: show_inline_image_upload,
                on_insert: handle_inline_image_uploaded,
            }

            if *show_cloud_drafts.read() {
                Modal {
                    open: show_cloud_drafts,
                    title: Some("Wiki Cloud Drafts (NIP-37)".to_string()),
                    size: Some(ModalSize::Lg),
                    on_close: move |_| show_cloud_drafts.set(false),
                    div { class: "space-y-4 p-4",
                        div { class: "flex items-center justify-between gap-2",
                            p { class: "text-xs text-muted-foreground",
                                "Encrypted drafts stored on your private relays (kind 31234 · target 30818)."
                            }
                            button {
                                r#type: "button",
                                disabled: *loading_cloud_drafts.read(),
                                class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs font-medium border border-border hover:bg-accent disabled:opacity-50 transition cursor-pointer shrink-0",
                                onclick: move |_| refresh_cloud_drafts(),
                                if *loading_cloud_drafts.read() {
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                } else {
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                "Refresh"
                            }
                        }

                        if *loading_cloud_drafts.read() && cloud_drafts.read().is_empty() {
                            div { class: "py-10 flex items-center justify-center gap-2 text-sm text-muted-foreground",
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                "Loading cloud drafts…"
                            }
                        } else if cloud_drafts.read().is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground border border-dashed border-border rounded-xl",
                                "No saved wiki cloud drafts found."
                            }
                        } else {
                            div { class: "space-y-2 max-h-80 overflow-y-auto scrollbar-styled",
                                for draft in cloud_drafts.read().clone() {
                                    {
                                        let draft_load = draft.clone();
                                        let del_id = draft.identifier.clone();
                                        let display_title = if draft.title.trim().is_empty() {
                                            "Untitled Wiki Draft".to_string()
                                        } else {
                                            draft.title.clone()
                                        };
                                        let snippet: String = draft.content.chars().take(120).collect();
                                        rsx! {
                                            div {
                                                key: "{draft.identifier}",
                                                class: "rounded-xl border border-border bg-card p-3 flex items-start justify-between gap-3",
                                                div { class: "min-w-0 flex-1 space-y-1",
                                                    div { class: "flex items-center gap-2",
                                                        span { class: "text-sm font-semibold text-foreground truncate", "{display_title}" }
                                                        span { class: "text-[11px] font-mono text-muted-foreground truncate", "{draft.identifier}" }
                                                    }
                                                    if !snippet.trim().is_empty() {
                                                        p { class: "text-xs text-muted-foreground line-clamp-2", "{snippet}" }
                                                    }
                                                }
                                                div { class: "flex items-center gap-1.5 shrink-0",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            pending_local_draft.set(None);
                                                            auto_identifier.set(false);
                                                            title.set(draft_load.title.clone());
                                                            if !is_editing {
                                                                identifier.set(draft_load.identifier.clone());
                                                            }
                                                            summary.set(draft_load.summary.clone());
                                                            content.set(draft_load.content.clone());
                                                            topics.set(draft_load.topics.clone());
                                                            selected_format.set(draft_load.format);
                                                            active_cloud_draft_id.set(Some(draft_load.identifier.clone()));
                                                            draft_badge.set(Some(ComposerDraftBadge::Saved("Cloud draft loaded".to_string())));
                                                            last_seen_content.set(draft_load.content.clone());
                                                            show_cloud_drafts.set(false);
                                                        },
                                                        "Load"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        title: "Delete cloud draft",
                                                        aria_label: "Delete cloud draft",
                                                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let id_to_delete = del_id.clone();
                                                            let session_gen = auth_store::session_generation();
                                                            spawn(async move {
                                                                match draft_store::delete_generic_draft(KIND_WIKI_ARTICLE, &id_to_delete).await {
                                                                    Ok(()) => {
                                                                        if !auth_store::session_current(session_gen) {
                                                                            return;
                                                                        }
                                                                        cloud_drafts.write().retain(|d| d.identifier != id_to_delete);
                                                                        if active_cloud_draft_id.peek().as_deref() == Some(id_to_delete.as_str()) {
                                                                            active_cloud_draft_id.set(None);
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        if auth_store::session_current(session_gen) {
                                                                            error.set(Some(format!("Failed to delete cloud draft: {e}")));
                                                                        }
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wiki_composer_session_reset_on_logout_and_account_switch() {
        let acct_a = WikiComposerSession {
            pubkey: Some("aaaa".repeat(16)),
            has_signer: true,
            session_gen: 1,
        };
        let acct_a_cold = WikiComposerSession {
            pubkey: Some("aaaa".repeat(16)),
            has_signer: false,
            session_gen: 1,
        };
        let logged_out = WikiComposerSession {
            pubkey: None,
            has_signer: false,
            session_gen: 2,
        };
        let acct_b = WikiComposerSession {
            pubkey: Some("bbbb".repeat(16)),
            has_signer: true,
            session_gen: 2,
        };

        // Cold signer attachment for the same account does not wipe in-progress edits.
        assert!(!should_reset_wiki_composer_on_session_change(&acct_a_cold, &acct_a));
        // Logout, signer detach, and in-place account switch MUST reset composer state.
        assert!(should_reset_wiki_composer_on_session_change(&acct_a, &logged_out));
        assert!(should_reset_wiki_composer_on_session_change(&acct_a, &acct_a_cold));
        assert!(should_reset_wiki_composer_on_session_change(&acct_a, &acct_b));

        assert_eq!(wiki_draft_account_key(Some("AABB")), "aabb");
        assert_eq!(wiki_draft_account_key(None), "anon");
        assert_ne!(
            wiki_draft_account_key(acct_a.pubkey.as_deref()),
            wiki_draft_account_key(acct_b.pubkey.as_deref())
        );
    }
}
