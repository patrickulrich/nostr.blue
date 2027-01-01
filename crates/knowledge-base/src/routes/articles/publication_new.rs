//! Publication Studio Composer (`/publications/new?:edit`)
//!
//! Creates and edits NKBIP-01 publications (`kind 30040` index + `kind 30041` sections):
//! - Fixed NKBIP-01 publish: `publish_publication_section` returns canonical `"30041:<pk>:<d>"` + 4th-element `event_id` version pinning, and `publish_publication_index_full` returns a canonical relay-hinted `naddr` and warms caches before redirecting.
//! - Live `AsciiDocContent` preview (with citations, `book::` links, and wikilinks).
//! - Crash-safe `LocalDraftStore` autosave + optional NIP-37 encrypted cloud draft sync (`kind 31234`).
//! - `NostrPublishOptionsBar` (`LONGFORM`), `ComposerTagChips`, `CitationPickerModal` & `BookPickerModal` buttons per section, section Up/Down reordering, `?edit=<naddr>` hydration, and collapsible Advanced Metadata card (`authors`+roles, `auto-update`, `version`, `i` IDs, `s` source URL, `published_on`, `published_by`, `collection`, derivative source).
use nostrblue_protocol::CompactSortExt;
use crate::components::composer::{
    ComposerCard, ComposerDraftBadge, ComposerField, ComposerSegmentedControl, ComposerShell,
    ComposerTagChips, ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar,
    SegmentedOption,
};
use crate::components::icons::{
    BookOpenIcon, BookmarkIcon, ChevronDownIcon, ChevronUpIcon, CloudIcon, FileTextIcon,
    RefreshIcon, SpinnerIcon, TrashIcon,
};
use crate::components::{
    AsciiDocContent, BookPickerModal, BookSelection, CitationPickerModal, CitationSelection,
    ImageInsertData, ImageUploadDialog, MarkdownEditor, MediaUploader, MentionSelection, Modal,
    ModalSize, NostrMentionDialog,
};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::stores::content::draft_store;
use crate::stores::content::local_draft_store::{Draft, LocalDraftStore};
use crate::stores::publication_store::{
    self, AutoUpdate, PublicationIndexParams, PublicationSection, PublicationType,
    SectionReference, KIND_CONTENT, KIND_INDEX,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip54::normalize_wiki_dtag;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostr::event::Kind;
use serde::{Deserialize, Serialize};

/// Normalize book picker markup so `[[...]]` is applied once and never double-wrapped.
fn format_book_insertion(markup: &str) -> String {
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SectionDraft {
    /// Stable local UI key so reordering/removing sections preserves local editor state.
    #[serde(default)]
    stable_id: String,
    title: String,
    #[serde(default)]
    identifier: String,
    content: String,
    /// Original `SectionReference` preserved verbatim (including `relay_hint` and 4th-element `event_id` pin).
    #[serde(default)]
    preserved_ref: Option<SectionReference>,
    /// True when this entry is unloaded, a nested `30040` sub-index, a non-`30041` kind
    /// (e.g. `30818`/`30023`), or authored by another pubkey and must be preserved verbatim.
    #[serde(default)]
    is_preserved_only: bool,
    /// Human-readable explanation displayed for read-only preserved references.
    #[serde(default)]
    preserved_reason: Option<String>,
    /// Baseline content fingerprint captured when hydrating an owned `30041` section in `?edit=` mode.
    /// Unchanged owned chapters reuse `preserved_ref` verbatim instead of republishing on every edit.
    #[serde(default)]
    baseline_hash: Option<u64>,
}

impl SectionDraft {
    fn ui_key(&self, idx: usize) -> String {
        if self.stable_id.is_empty() {
            format!("sec-ed-{idx}")
        } else {
            self.stable_id.clone()
        }
    }

    fn content_fingerprint(&self) -> u64 {
        calculate_multi_hash(&[&self.title, &self.identifier, &self.content])
    }

    /// Returns `Some(&SectionReference)` when this section should reuse its original
    /// index reference verbatim rather than publishing a new `kind 30041` event:
    /// - Always for `is_preserved_only` entries (nested `30040`, non-`30041` kinds,
    ///   third-party authored sections, or unloaded references);
    /// - Also for owned `kind 30041` sections whose title, identifier, and content
    ///   are unchanged from their hydrated baseline.
    fn reusable_preserved_ref(&self) -> Option<&SectionReference> {
        let orig = self.preserved_ref.as_ref()?;
        if self.is_preserved_only || self.baseline_hash == Some(self.content_fingerprint()) {
            Some(orig)
        } else {
            None
        }
    }
}

/// Build an editor [`SectionDraft`] when hydrating an existing publication in `?edit=` mode.
///
/// Preserves ANY section verbatim (`is_preserved_only = true`, keeping `relay_hint` and
/// 4th-element `event_id` pin intact) unless it is a loaded `kind 30041` event authored by
/// `active_editor_pubkey`. Owned `kind 30041` sections also record a `baseline_hash` so
/// unchanged chapters reuse their existing `SectionReference` without republishing.
fn hydrate_section_draft(
    idx: usize,
    sref: &SectionReference,
    section: Option<&PublicationSection>,
    fallback_title: Option<&str>,
    active_editor_pubkey: Option<&str>,
) -> SectionDraft {
    let stable_id = format!("sec-hyd-{idx}-{}", sref.address);
    let Some(sec) = section else {
        return SectionDraft {
            stable_id,
            title: fallback_title.unwrap_or(&sref.address).to_string(),
            identifier: sref.address.clone(),
            content: String::new(),
            preserved_ref: Some(sref.clone()),
            is_preserved_only: true,
            preserved_reason: Some(
                "Existing section reference could not be loaded and will be preserved verbatim on update."
                    .to_string(),
            ),
            baseline_hash: None,
        };
    };

    if sec.is_index {
        return SectionDraft {
            stable_id,
            title: sec.title.clone(),
            identifier: sref.address.clone(),
            content: String::new(),
            preserved_ref: Some(sref.clone()),
            is_preserved_only: true,
            preserved_reason: Some(
                "Nested sub-index (kind 30040) preserved verbatim on update (including relay hint & version pin)."
                    .to_string(),
            ),
            baseline_hash: None,
        };
    }

    if sec.event.kind != Kind::Custom(KIND_CONTENT) {
        return SectionDraft {
            stable_id,
            title: sec.title.clone(),
            identifier: sref.address.clone(),
            content: String::new(),
            preserved_ref: Some(sref.clone()),
            is_preserved_only: true,
            preserved_reason: Some(format!(
                "Linked kind {} entry preserved verbatim on update (including relay hint & version pin).",
                sec.event.kind.as_u16()
            )),
            baseline_hash: None,
        };
    }

    let is_owned_by_editor = active_editor_pubkey
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|me| sec.event.pubkey.to_hex().eq_ignore_ascii_case(me));

    if !is_owned_by_editor {
        return SectionDraft {
            stable_id,
            title: sec.title.clone(),
            identifier: sref.address.clone(),
            content: String::new(),
            preserved_ref: Some(sref.clone()),
            is_preserved_only: true,
            preserved_reason: Some(
                "Section authored by another pubkey — preserved verbatim on update (including relay hint & version pin)."
                    .to_string(),
            ),
            baseline_hash: None,
        };
    }

    let mut draft = SectionDraft {
        stable_id,
        title: sec.title.clone(),
        identifier: sec.d_tag.clone(),
        content: sec.content.clone(),
        preserved_ref: Some(sref.clone()),
        is_preserved_only: false,
        preserved_reason: None,
        baseline_hash: None,
    };
    draft.baseline_hash = Some(draft.content_fingerprint());
    draft
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct PublicationLocalDraft {
    title: String,
    identifier: String,
    summary: String,
    author_name: String,
    cover_image: String,
    pub_type: String,
    auto_update: String,
    version: String,
    source_url: String,
    published_on: String,
    published_by: String,
    collection: String,
    external_ids_csv: String,
    derivative_author: String,
    derivative_source: String,
    topics: Vec<String>,
    sections: Vec<SectionDraft>,
    saved_at: u64,
}

impl PublicationLocalDraft {
    fn fingerprint(&self) -> u64 {
        let topics_joined = self.topics.join(",");
        let secs_joined = self
            .sections
            .iter()
            .map(|sec| format!("{}\0{}\0{}", sec.title, sec.identifier, sec.content))
            .collect::<Vec<_>>()
            .join("\x1e");
        calculate_multi_hash(&[
            &self.title,
            &self.identifier,
            &self.summary,
            &self.author_name,
            &self.cover_image,
            &self.pub_type,
            &self.auto_update,
            &self.version,
            &self.source_url,
            &self.published_on,
            &self.published_by,
            &self.collection,
            &self.external_ids_csv,
            &self.derivative_author,
            &self.derivative_source,
            &topics_joined,
            &secs_joined,
        ])
    }

    /// Serialize as a valid NIP-37 unsigned `kind 30040` Nostr event JSON payload
    /// (`{ kind, pubkey, created_at, content, tags }`) with NKBIP-01 tags and
    /// in-progress draft sections encoded inside `content`.
    fn to_unsigned_event_json(&self, pubkey: &str, created_at: u64) -> Result<String, String> {
        let mut tags: Vec<Vec<String>> = vec![
            vec!["d".to_string(), self.identifier.clone()],
            vec!["title".to_string(), self.title.clone()],
            vec!["type".to_string(), self.pub_type.clone()],
            vec!["auto-update".to_string(), self.auto_update.clone()],
        ];
        if !self.summary.trim().is_empty() {
            tags.push(vec!["summary".to_string(), self.summary.clone()]);
        }
        if !self.cover_image.trim().is_empty() {
            tags.push(vec!["image".to_string(), self.cover_image.clone()]);
        }
        for entry in self
            .author_name
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let (Some(open), Some(close)) = (entry.rfind('('), entry.rfind(')'))
                && open < close
            {
                let name = entry[..open].trim().to_string();
                let role = entry[open + 1..close].trim().to_string();
                if role.is_empty() {
                    tags.push(vec!["author".to_string(), name]);
                } else {
                    tags.push(vec!["author".to_string(), name, role]);
                }
            } else {
                tags.push(vec!["author".to_string(), entry.to_string()]);
            }
        }
        if !self.version.trim().is_empty() {
            tags.push(vec!["version".to_string(), self.version.clone()]);
        }
        if !self.source_url.trim().is_empty() {
            tags.push(vec!["s".to_string(), self.source_url.clone()]);
        }
        if !self.published_on.trim().is_empty() {
            tags.push(vec!["published_on".to_string(), self.published_on.clone()]);
        }
        if !self.published_by.trim().is_empty() {
            tags.push(vec!["published_by".to_string(), self.published_by.clone()]);
        }
        if !self.collection.trim().is_empty() {
            tags.push(vec!["C".to_string(), self.collection.clone()]);
        }
        for ext_id in self
            .external_ids_csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            tags.push(vec!["i".to_string(), ext_id.to_string()]);
        }
        if !self.derivative_author.trim().is_empty() {
            tags.push(vec!["p".to_string(), self.derivative_author.trim().to_string()]);
        }
        if !self.derivative_source.trim().is_empty() {
            let trimmed = self.derivative_source.trim();
            let key = if trimmed.contains(':') { "A" } else { "E" };
            tags.push(vec![key.to_string(), trimmed.to_string()]);
        }
        for topic in &self.topics {
            if !topic.trim().is_empty() {
                tags.push(vec!["t".to_string(), topic.clone()]);
            }
        }
        for sec in &self.sections {
            if let Some(ref sref) = sec.preserved_ref {
                let mut a_tag = vec!["a".to_string(), sref.address.clone()];
                let relay = sref.relay_hint.as_deref().unwrap_or("");
                if let Some(ref eid) = sref.event_id {
                    a_tag.push(relay.to_string());
                    a_tag.push(eid.clone());
                } else if !relay.is_empty() {
                    a_tag.push(relay.to_string());
                }
                tags.push(a_tag);
            }
        }
        let sections_content = if self.sections.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&serde_json::json!({ "sections": self.sections }))
                .map_err(|e| format!("Failed to serialize draft sections: {e}"))?
        };
        let unsigned_event = serde_json::json!({
            "kind": KIND_INDEX,
            "pubkey": pubkey,
            "created_at": created_at,
            "content": sections_content,
            "tags": tags,
        });
        serde_json::to_string(&unsigned_event)
            .map_err(|e| format!("Failed to serialize publication draft event: {e}"))
    }

    /// Parse a decrypted NIP-37 publication draft payload, supporting standard
    /// unsigned `kind 30040` Nostr event JSON as well as legacy internal-struct
    /// JSON so existing cloud drafts remain restorable.
    fn from_draft_payload(d_tag: &str, json: &str, updated_at: u64) -> Result<Self, String> {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(json)
            && value.get("kind").and_then(|v| v.as_u64()) == Some(u64::from(KIND_INDEX))
            && let Some(raw_tags) = value.get("tags").and_then(|v| v.as_array())
        {
            let created_at = value
                .get("created_at")
                .and_then(|v| v.as_u64())
                .unwrap_or(updated_at);
            let mut draft = PublicationLocalDraft {
                pub_type: PublicationType::Book.as_str().to_string(),
                auto_update: AutoUpdate::No.as_str().to_string(),
                saved_at: updated_at.max(created_at),
                ..Default::default()
            };
            let mut authors: Vec<String> = Vec::new();
            let mut ext_ids: Vec<String> = Vec::new();
            for tag_val in raw_tags {
                let Some(arr) = tag_val.as_array() else {
                    continue;
                };
                if arr.len() < 2 {
                    continue;
                }
                let key = arr[0].as_str().unwrap_or("");
                let val = arr[1].as_str().unwrap_or("");
                match key {
                    "d" => draft.identifier = val.to_string(),
                    "title" => draft.title = val.to_string(),
                    "type" => draft.pub_type = val.to_string(),
                    "auto-update" => draft.auto_update = val.to_string(),
                    "summary" => draft.summary = val.to_string(),
                    "image" => draft.cover_image = val.to_string(),
                    "author" => {
                        let role = arr.get(2).and_then(|v| v.as_str()).unwrap_or("").trim();
                        if role.is_empty() {
                            authors.push(val.to_string());
                        } else {
                            authors.push(format!("{val} ({role})"));
                        }
                    }
                    "version" => draft.version = val.to_string(),
                    "s" => draft.source_url = val.to_string(),
                    "published_on" => draft.published_on = val.to_string(),
                    "published_by" => draft.published_by = val.to_string(),
                    "C" => draft.collection = val.to_string(),
                    "i" if !val.trim().is_empty() => ext_ids.push(val.to_string()),
                    "p" => draft.derivative_author = val.to_string(),
                    "A" | "E" => draft.derivative_source = val.to_string(),
                    "t" if !val.trim().is_empty() => draft.topics.push(val.to_string()),
                    _ => {}
                }
            }
            draft.author_name = authors.join(", ");
            draft.external_ids_csv = ext_ids.join(", ");
            if draft.identifier.is_empty() {
                draft.identifier = d_tag.to_string();
            }
            if let Some(content_str) = value.get("content").and_then(|v| v.as_str())
                && !content_str.trim().is_empty()
                && let Ok(content_val) = serde_json::from_str::<serde_json::Value>(content_str)
                && let Some(secs_val) = content_val.get("sections")
                && let Ok(parsed_sections) =
                    serde_json::from_value::<Vec<SectionDraft>>(secs_val.clone())
            {
                draft.sections = parsed_sections;
            }
            return Ok(draft);
        }

        // Legacy fallback: previously encrypted raw `PublicationLocalDraft` struct JSON.
        let mut legacy = serde_json::from_str::<PublicationLocalDraft>(json)
            .map_err(|e| format!("Failed to parse publication draft: {e}"))?;
        if legacy.identifier.is_empty() {
            legacy.identifier = d_tag.to_string();
        }
        if legacy.saved_at == 0 {
            legacy.saved_at = updated_at;
        }
        Ok(legacy)
    }
}

impl Draft for PublicationLocalDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

const PUB_DRAFT_STORE: LocalDraftStore<PublicationLocalDraft> =
    LocalDraftStore::new("publication_draft");

#[derive(Clone, Debug, PartialEq, Eq)]
struct PublicationComposerSession {
    pubkey: Option<String>,
    has_signer: bool,
    session_gen: u64,
}

fn publication_draft_account_key(pubkey: Option<&str>) -> String {
    pubkey
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "anon".to_string())
}

fn should_reset_publication_composer_on_session_change(
    prev: &PublicationComposerSession,
    next: &PublicationComposerSession,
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

#[component]
pub fn PublicationNew(#[props(default)] edit: Option<String>) -> Element {
    let nav = use_navigator();
    let is_editing = edit.as_ref().is_some_and(|e| !e.trim().is_empty());
    let draft_scope = edit
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("new")
        .to_string();

    let mut title = use_signal(String::new);
    let mut identifier = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut author_name = use_signal(String::new);
    let mut cover_image = use_signal(String::new);
    let mut pub_type = use_signal(|| PublicationType::Book);
    let mut auto_update = use_signal(|| AutoUpdate::No);
    let mut version = use_signal(String::new);
    let mut source_url = use_signal(String::new);
    let mut published_on = use_signal(String::new);
    let mut published_by = use_signal(String::new);
    let mut collection = use_signal(String::new);
    let mut external_ids_text = use_signal(String::new);
    let mut derivative_author = use_signal(String::new);
    let mut derivative_source = use_signal(String::new);
    let mut topics = use_signal(Vec::<String>::new);
    let mut auto_identifier = use_signal(|| !is_editing);
    let mut sections = use_signal(Vec::<SectionDraft>::new);

    let mut show_preview = use_signal(|| false);
    let mut show_advanced = use_signal(|| false);
    let mut saving = use_signal(|| false);
    let mut saving_cloud_draft = use_signal(|| false);
    let mut draft_badge = use_signal(|| None::<ComposerDraftBadge>);
    let mut error = use_signal(|| None::<String>);
    let mut hydrated = use_signal(|| false);
    let mut pending_local_draft = use_signal(|| None::<PublicationLocalDraft>);
    let mut remote_baseline_hash = use_signal(|| None::<u64>);
    let mut cloud_drafts = use_signal(Vec::<PublicationLocalDraft>::new);
    let mut loading_cloud_drafts = use_signal(|| false);
    let mut show_cloud_drafts = use_signal(|| false);
    let mut active_cloud_draft_id = use_signal(|| None::<String>);
    let cloud_drafts_guard = use_stale_guard();
    let nostr_options = use_signal(NostrOptionsState::default);

    // Picker modal state scoped to the active section index.
    let mut picker_target_idx = use_signal(|| None::<usize>);
    let mut show_citation_picker = use_signal(|| false);
    let mut show_book_picker = use_signal(|| false);
    let mut show_inline_image_upload = use_signal(|| false);
    let mut show_mention_dialog = use_signal(|| false);
    let mut next_section_uid = use_signal(|| 1usize);
    let hydrate_guard = use_stale_guard();
    let mut active_scope = use_signal(|| draft_scope.clone());
    let mut last_edit_prop = use_signal(|| edit.clone());
    let mut last_session = use_signal(|| PublicationComposerSession {
        pubkey: auth_store::AUTH_STATE.peek().pubkey.clone(),
        has_signer: *nostr_client::HAS_SIGNER.peek(),
        session_gen: auth_store::session_generation(),
    });

    // Reset form & hydration state if `?edit=` changes in place.
    use_effect(use_reactive(&edit, move |next_edit| {
        if *last_edit_prop.peek() == next_edit {
            return;
        }
        let next_is_editing = next_edit.as_ref().is_some_and(|e| !e.trim().is_empty());
        let next_scope = next_edit
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("new")
            .to_string();
        last_edit_prop.set(next_edit);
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
        author_name.set(String::new());
        cover_image.set(String::new());
        pub_type.set(PublicationType::Book);
        auto_update.set(AutoUpdate::No);
        version.set(String::new());
        source_url.set(String::new());
        published_on.set(String::new());
        published_by.set(String::new());
        collection.set(String::new());
        external_ids_text.set(String::new());
        derivative_author.set(String::new());
        derivative_source.set(String::new());
        topics.set(Vec::new());
        sections.set(Vec::new());
        auto_identifier.set(!next_is_editing);
        hydrated.set(false);
    }));

    // Reset all decrypted NIP-37 drafts, local draft prompts, and editor fields on
    // logout, signer detach, or in-place account switch so Account A's drafts never
    // leak into Account B or overwrite Account A's LocalDraftStore slot.
    use_effect(move || {
        let next = PublicationComposerSession {
            pubkey: auth_store::AUTH_STATE.read().pubkey.clone(),
            has_signer: *nostr_client::HAS_SIGNER.read(),
            session_gen: auth_store::session_generation(),
        };
        let prev = last_session.peek().clone();
        if prev == next {
            return;
        }
        last_session.set(next.clone());
        if should_reset_publication_composer_on_session_change(&prev, &next) {
            cloud_drafts_guard.bump();
            hydrate_guard.bump();
            cloud_drafts.set(Vec::new());
            loading_cloud_drafts.set(false);
            show_cloud_drafts.set(false);
            active_cloud_draft_id.set(None);
            pending_local_draft.set(None);
            remote_baseline_hash.set(None);
            draft_badge.set(None);
            error.set(None);
            title.set(String::new());
            identifier.set(String::new());
            summary.set(String::new());
            author_name.set(String::new());
            cover_image.set(String::new());
            pub_type.set(PublicationType::Book);
            auto_update.set(AutoUpdate::No);
            version.set(String::new());
            source_url.set(String::new());
            published_on.set(String::new());
            published_by.set(String::new());
            collection.set(String::new());
            external_ids_text.set(String::new());
            derivative_author.set(String::new());
            derivative_source.set(String::new());
            topics.set(Vec::new());
            sections.set(Vec::new());
            let cur_editing = last_edit_prop
                .peek()
                .as_ref()
                .is_some_and(|e| !e.trim().is_empty());
            auto_identifier.set(!cur_editing);
            hydrated.set(false);
        }
    });

    // Load NIP-37 publication cloud drafts (`kind 31234`, `k = "30040"`) once signer & user relays are ready.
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
            match draft_store::load_generic_drafts(KIND_INDEX).await {
                Ok(raw) => {
                    if cloud_drafts_guard.is_stale(token)
                        || !auth_store::session_current(session_gen)
                        || !*nostr_client::HAS_SIGNER.peek()
                    {
                        return;
                    }
                    let mut parsed: Vec<PublicationLocalDraft> = raw
                        .into_iter()
                        .filter_map(|(d_tag, json, ts)| {
                            PublicationLocalDraft::from_draft_payload(&d_tag, &json, ts).ok()
                        })
                        .collect();
                    parsed.sort_compact_by(|a, b| b.saved_at.cmp(&a.saved_at));
                    cloud_drafts.set(parsed);
                }
                Err(e) => {
                    log::warn!("Failed to load publication NIP-37 drafts: {e}");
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

    // Hydrate from `?edit=<naddr>` or local draft store.
    let edit_for_effect = edit.clone();
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&edit_for_effect, &client_init),
        move |(edit_opt, init)| {
            let active_editor_pk = auth_store::AUTH_STATE.read().pubkey.clone();
            let current_acc = publication_draft_account_key(active_editor_pk.as_deref());
            if *hydrated.read() {
                return;
            }
            let scope_for_load = active_scope.peek().clone();
            if let Some(naddr_str) = edit_opt.filter(|s| !s.trim().is_empty()) {
                if !init {
                    return;
                }
                let session_gen = auth_store::session_generation();
                let token = hydrate_guard.bump();
                let acc = current_acc;
                let scope = scope_for_load;
                let editor_pk = active_editor_pk;
                spawn(async move {
                    // Read any crash-saved local draft BEFORE hydration completes so autosave
                    // can never overwrite it with initial/remote state.
                    let saved_local = PUB_DRAFT_STORE.read(&[&acc, &scope]);
                    match publication_store::fetch_publication_tree(&naddr_str).await {
                        Ok(tree) => {
                            if hydrate_guard.is_stale(token)
                                || !auth_store::session_current(session_gen)
                            {
                                return;
                            }
                            let root = &tree.root;
                            let authors_str = root
                                .authors
                                .iter()
                                .map(|(n, r)| match r {
                                    Some(role) => format!("{n} ({role})"),
                                    None => n.clone(),
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            let mut drafts = Vec::new();
                            for (idx, sref) in root.section_addresses.iter().enumerate() {
                                let fallback_title = tree
                                    .nodes
                                    .get(&sref.address)
                                    .map(|n| n.title.as_str());
                                drafts.push(hydrate_section_draft(
                                    idx,
                                    sref,
                                    tree.sections.get(&sref.address),
                                    fallback_title,
                                    editor_pk.as_deref(),
                                ));
                            }
                            let remote_snapshot = PublicationLocalDraft {
                                title: root.title.clone(),
                                identifier: root.d_tag.clone(),
                                summary: root.summary.clone().unwrap_or_default(),
                                author_name: authors_str.clone(),
                                cover_image: root.cover_image.clone().unwrap_or_default(),
                                pub_type: root.pub_type.as_str().to_string(),
                                auto_update: root.auto_update.as_str().to_string(),
                                version: root.version.clone().unwrap_or_default(),
                                source_url: root.source_url.clone().unwrap_or_default(),
                                published_on: root.published_on_str.clone().unwrap_or_default(),
                                published_by: root.published_by.clone().unwrap_or_default(),
                                collection: root.collection.clone().unwrap_or_default(),
                                external_ids_csv: root.external_ids.join(", "),
                                derivative_author: root.original_author.clone().unwrap_or_default(),
                                derivative_source: root.original_event.clone().unwrap_or_default(),
                                topics: root.topics.clone(),
                                sections: drafts.clone(),
                                saved_at: 0,
                            };
                            let remote_fp = remote_snapshot.fingerprint();
                            remote_baseline_hash.set(Some(remote_fp));

                            auto_identifier.set(false);
                            title.set(remote_snapshot.title);
                            identifier.set(remote_snapshot.identifier);
                            summary.set(remote_snapshot.summary);
                            author_name.set(remote_snapshot.author_name);
                            cover_image.set(remote_snapshot.cover_image);
                            pub_type.set(root.pub_type);
                            auto_update.set(root.auto_update);
                            version.set(remote_snapshot.version);
                            source_url.set(remote_snapshot.source_url);
                            published_on.set(remote_snapshot.published_on);
                            published_by.set(remote_snapshot.published_by);
                            collection.set(remote_snapshot.collection);
                            external_ids_text.set(remote_snapshot.external_ids_csv);
                            derivative_author.set(remote_snapshot.derivative_author);
                            derivative_source.set(remote_snapshot.derivative_source);
                            topics.set(remote_snapshot.topics);
                            sections.set(drafts);

                            if let Some(saved) = saved_local
                                && (!saved.title.trim().is_empty() || !saved.sections.is_empty())
                                && saved.fingerprint() != remote_fp
                            {
                                pending_local_draft.set(Some(saved));
                            }
                            hydrated.set(true);
                        }
                        Err(e) => {
                            if !hydrate_guard.is_stale(token)
                                && auth_store::session_current(session_gen)
                            {
                                error.set(Some(format!("Could not load publication for editing: {e}")));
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

            if let Some(saved) = PUB_DRAFT_STORE.read(&[&current_acc, &scope_for_load]) {
                if !saved.identifier.is_empty() {
                    auto_identifier.set(false);
                    identifier.set(saved.identifier);
                }
                title.set(saved.title);
                summary.set(saved.summary);
                author_name.set(saved.author_name);
                cover_image.set(saved.cover_image);
                pub_type.set(PublicationType::from_str(&saved.pub_type));
                auto_update.set(AutoUpdate::from_str(&saved.auto_update));
                version.set(saved.version);
                source_url.set(saved.source_url);
                published_on.set(saved.published_on);
                published_by.set(saved.published_by);
                collection.set(saved.collection);
                external_ids_text.set(saved.external_ids_csv);
                derivative_author.set(saved.derivative_author);
                derivative_source.set(saved.derivative_source);
                topics.set(saved.topics);
                sections.set(saved.sections);
                draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft".to_string())));
            }
            hydrated.set(true);
        },
    ));

    // Crash-safe local autosave (strictly gated on completed hydration and no pending restore prompt).
    use_effect(move || {
        let current_acc =
            publication_draft_account_key(auth_store::AUTH_STATE.read().pubkey.as_deref());
        let scope_for_save = active_scope.read().clone();
        let is_hydrated = *hydrated.read();
        let has_pending_prompt = pending_local_draft.read().is_some();
        let t = title.read().clone();
        let id = identifier.read().clone();
        let s = summary.read().clone();
        let a = author_name.read().clone();
        let c = cover_image.read().clone();
        let pt = *pub_type.read();
        let au = *auto_update.read();
        let ver = version.read().clone();
        let src = source_url.read().clone();
        let pon = published_on.read().clone();
        let pby = published_by.read().clone();
        let col = collection.read().clone();
        let ext = external_ids_text.read().clone();
        let da = derivative_author.read().clone();
        let ds = derivative_source.read().clone();
        let tps = topics.read().clone();
        let secs = sections.read().clone();
        let baseline = *remote_baseline_hash.read();
        if !is_hydrated || has_pending_prompt {
            return;
        }
        if t.trim().is_empty() && secs.is_empty() {
            PUB_DRAFT_STORE.clear(&[&current_acc, &scope_for_save]);
            return;
        }
        let snapshot = PublicationLocalDraft {
            title: t,
            identifier: id,
            summary: s,
            author_name: a,
            cover_image: c,
            pub_type: pt.as_str().to_string(),
            auto_update: au.as_str().to_string(),
            version: ver,
            source_url: src,
            published_on: pon,
            published_by: pby,
            collection: col,
            external_ids_csv: ext,
            derivative_author: da,
            derivative_source: ds,
            topics: tps,
            sections: secs,
            saved_at: crate::platform::timestamp::now_secs(),
        };
        if baseline.is_some_and(|h| h == snapshot.fingerprint()) {
            return;
        }
        PUB_DRAFT_STORE.save(&[&current_acc, &scope_for_save], &snapshot);
    });

    let content_hash = use_memo(move || {
        let t = title.read();
        let id = identifier.read();
        let s = summary.read();
        let a = author_name.read();
        let c = cover_image.read();
        let tps = topics.read().join(",");
        let secs = sections
            .read()
            .iter()
            .map(|sec| format!("{}\0{}\0{}", sec.title, sec.identifier, sec.content))
            .collect::<Vec<_>>()
            .join("\x1e");
        calculate_multi_hash(&[&t, &id, &s, &a, &c, &tps, &secs])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        if *auto_identifier.read() {
            identifier.set(normalize_wiki_dtag(&title.read()));
        }
    });

    let add_section = move |_| {
        let uid = *next_section_uid.peek();
        next_section_uid.set(uid + 1);
        let mut secs = sections.peek().clone();
        secs.push(SectionDraft {
            stable_id: format!("sec-new-{uid}"),
            ..Default::default()
        });
        sections.set(secs);
    };

    // Optional NIP-37 encrypted cloud draft sync (`kind 31234` targeting `kind 30040`).
    let save_cloud_draft = move |_| {
        if !*nostr_client::HAS_SIGNER.peek() || *saving_cloud_draft.peek() {
            return;
        }
        let d_id = {
            let cur = identifier.peek().trim().to_string();
            if cur.is_empty() {
                "untitled-publication".to_string()
            } else {
                cur
            }
        };
        let snapshot = PublicationLocalDraft {
            title: title.peek().clone(),
            identifier: d_id.clone(),
            summary: summary.peek().clone(),
            author_name: author_name.peek().clone(),
            cover_image: cover_image.peek().clone(),
            pub_type: pub_type.peek().as_str().to_string(),
            auto_update: auto_update.peek().as_str().to_string(),
            version: version.peek().clone(),
            source_url: source_url.peek().clone(),
            published_on: published_on.peek().clone(),
            published_by: published_by.peek().clone(),
            collection: collection.peek().clone(),
            external_ids_csv: external_ids_text.peek().clone(),
            derivative_author: derivative_author.peek().clone(),
            derivative_source: derivative_source.peek().clone(),
            topics: topics.peek().clone(),
            sections: sections.peek().clone(),
            saved_at: crate::platform::timestamp::now_secs(),
        };
        let session_gen = auth_store::session_generation();
        saving_cloud_draft.set(true);
        draft_badge.set(Some(ComposerDraftBadge::Saving));
        spawn(async move {
            let pubkey = auth_store::get_pubkey().unwrap_or_default();
            match snapshot.to_unsigned_event_json(&pubkey, snapshot.saved_at) {
                Ok(json) => match draft_store::save_generic_draft(KIND_INDEX, &d_id, &json).await {
                    Ok(_) => {
                        if !auth_store::session_current(session_gen) {
                            saving_cloud_draft.set(false);
                            return;
                        }
                        active_cloud_draft_id.set(Some(d_id.clone()));
                        let mut list = cloud_drafts.write();
                        list.retain(|d| d.identifier != d_id);
                        list.insert(0, snapshot);
                        drop(list);
                        draft_badge.set(Some(ComposerDraftBadge::Saved("Cloud draft".to_string())));
                    }
                    Err(e) => {
                        if auth_store::session_current(session_gen) {
                            error.set(Some(format!("Cloud draft failed: {e}")));
                            draft_badge.set(Some(ComposerDraftBadge::Dirty));
                        }
                    }
                },
                Err(e) => {
                    if auth_store::session_current(session_gen) {
                        error.set(Some(format!("Cloud draft serialize failed: {e}")));
                        draft_badge.set(Some(ComposerDraftBadge::Dirty));
                    }
                }
            }
            saving_cloud_draft.set(false);
        });
    };

    let handle_submit = use_callback(move |_: ()| {
        if !*nostr_client::CLIENT_INITIALIZED.peek() {
            error.set(Some("Client not initialized yet".to_string()));
            return;
        }
        if !*nostr_client::HAS_SIGNER.peek() {
            error.set(Some("Sign in with a writable signer to publish".to_string()));
            return;
        }
        let title_val = title.peek().clone();
        let identifier_val = identifier.peek().clone();
        if title_val.trim().is_empty() {
            error.set(Some("Title is required".to_string()));
            return;
        }
        if identifier_val.trim().is_empty() {
            error.set(Some("Identifier is required".to_string()));
            return;
        }
        if sections.peek().is_empty() {
            error.set(Some("Add at least one section".to_string()));
            return;
        }
        let summary_val = summary.peek().clone();
        let author_val = author_name.peek().clone();
        let cover_val = cover_image.peek().clone();
        let type_val = *pub_type.peek();
        let auto_update_val = *auto_update.peek();
        let version_val = version.peek().clone();
        let source_url_val = source_url.peek().clone();
        let published_on_val = published_on.peek().clone();
        let published_by_val = published_by.peek().clone();
        let collection_val = collection.peek().clone();
        let external_ids_val = external_ids_text.peek().clone();
        let deriv_auth_val = derivative_author.peek().clone();
        let deriv_src_val = derivative_source.peek().clone();
        let topics_val = topics.peek().clone();
        let sections_val = sections.peek().clone();
        let pub_opts = nostr_options.peek().to_publish_options();
        let acc_c = publication_draft_account_key(auth_store::get_pubkey().as_deref());
        let session_gen = auth_store::session_generation();
        let scope_c = active_scope.peek().clone();

        spawn(async move {
            saving.set(true);
            error.set(None);

            // 1. Publish modified owned Kind 30041 sections while preserving nested `30040` sub-indexes,
            //    non-`30041` / third-party entries, unloaded refs, and unchanged owned chapters verbatim.
            let mut section_refs: Vec<SectionReference> = Vec::new();
            for (idx, section) in sections_val.iter().enumerate() {
                if let Some(orig_ref) = section.reusable_preserved_ref() {
                    section_refs.push(orig_ref.clone());
                    continue;
                }
                let sec_title = if section.title.trim().is_empty() {
                    format!("Section {}", idx + 1)
                } else {
                    section.title.trim().to_string()
                };
                let sec_d = if section.identifier.trim().is_empty() {
                    format!("{}-{}", identifier_val, idx + 1)
                } else {
                    section.identifier.trim().to_string()
                };
                let mut sec_book = crate::utils::nkbip08::BookReference::new(&title_val)
                    .with_section(&sec_d);
                if !collection_val.trim().is_empty() {
                    sec_book = sec_book.with_collection(&collection_val);
                }
                if !version_val.trim().is_empty() {
                    sec_book = sec_book.with_version(&version_val);
                }
                match publication_store::publish_publication_section_with_metadata(
                    &sec_title,
                    &section.content,
                    Some(&sec_d),
                    Some(&sec_book),
                    Some(&pub_opts),
                )
                .await
                {
                    Ok(published_ref) => {
                        section_refs.push(SectionReference {
                            address: published_ref.coordinate,
                            relay_hint: published_ref.relay_hint,
                            event_id: Some(published_ref.event_id),
                        });
                    }
                    Err(e) => {
                        error.set(Some(format!("Failed to publish section {}: {e}", idx + 1)));
                        saving.set(false);
                        return;
                    }
                }
            }

            // Parse optional `Name (role), Name 2` authors list.
            let parsed_authors: Vec<(String, Option<String>)> = author_val
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|entry| {
                    if let (Some(open), Some(close)) = (entry.rfind('('), entry.rfind(')'))
                        && open < close
                    {
                        let name = entry[..open].trim().to_string();
                        let role = entry[open + 1..close].trim().to_string();
                        (name, (!role.is_empty()).then_some(role))
                    } else {
                        (entry.to_string(), None)
                    }
                })
                .collect();

            let external_ids: Vec<String> = external_ids_val
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();

            let opt_str = |s: String| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            };

            // 2. Publish Kind 30040 index and navigate to canonical bech32 `naddr`.
            match publication_store::publish_publication_index_full(PublicationIndexParams {
                title: title_val,
                identifier: Some(identifier_val),
                summary: opt_str(summary_val),
                cover_image: opt_str(cover_val),
                pub_type: type_val,
                authors: parsed_authors,
                topics: topics_val,
                auto_update: auto_update_val,
                version: opt_str(version_val),
                external_ids,
                source_url: opt_str(source_url_val),
                published_on: opt_str(published_on_val),
                published_by: opt_str(published_by_val),
                collection: opt_str(collection_val),
                derivative_author_pubkey: opt_str(deriv_auth_val),
                derivative_source_coord: opt_str(deriv_src_val),
                section_addresses: section_refs,
                publish_options: Some(pub_opts),
            })
            .await
            {
                Ok(naddr) => {
                    PUB_DRAFT_STORE.clear(&[&acc_c, &scope_c]);
                    if auth_store::session_current(session_gen) {
                        let cloud_id_opt = active_cloud_draft_id.peek().clone();
                        if let Some(cloud_id) = cloud_id_opt {
                            let _ = draft_store::delete_generic_draft(KIND_INDEX, &cloud_id).await;
                        }
                        unsaved.mark_saved(*content_hash.peek());
                        nav.push(crate::route_paths::publication_detail(&naddr));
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

    let insert_into_target_section = move |text: String| {
        let Some(idx) = *picker_target_idx.peek() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let Some((textarea_id, current_content)) = sections.peek().get(idx).map(|sec| {
            (
                format!("pub-section-editor-{}", sec.ui_key(idx)),
                sec.content.clone(),
            )
        }) else {
            return;
        };
        spawn(async move {
            let (raw_start, raw_end) = match crate::platform::editor_dom::read_selection_range(
                &textarea_id,
                &current_content,
            )
            .await
            {
                Some(range) => range,
                None => (current_content.len(), current_content.len()),
            };
            let mut secs = sections.write();
            let Some(sec) = secs.get_mut(idx) else {
                return;
            };
            let current = sec.content.clone();
            let safe_start = current.floor_char_boundary(raw_start.min(current.len()));
            let safe_end = current.floor_char_boundary(raw_end.min(current.len()));
            let (s, e) = if safe_start <= safe_end {
                (safe_start, safe_end)
            } else {
                (safe_end, safe_start)
            };
            let needs_leading_space = s > 0
                && !current[..s].ends_with([' ', '\n', '\t'])
                && !text.starts_with([' ', '\n']);
            let insertion = if needs_leading_space {
                format!(" {text}")
            } else {
                text
            };
            let new_content = format!("{}{}{}", &current[..s], insertion, &current[e..]);
            let new_cursor = s + insertion.len();
            sec.content = new_content.clone();
            drop(secs);
            crate::platform::timer::sleep_ms(10).await;
            crate::platform::editor_dom::write_value_and_caret(
                &textarea_id,
                &new_content,
                new_cursor,
            )
            .await;
        });
    };

    let handle_citation_select = move |sel: CitationSelection| {
        insert_into_target_section(sel.markup);
    };

    let handle_book_select = move |sel: BookSelection| {
        insert_into_target_section(format_book_insertion(&sel.markup));
    };

    let handle_inline_image_uploaded = move |data: ImageInsertData| {
        insert_into_target_section(data.to_markdown());
    };

    let handle_mention_select = move |selection: MentionSelection| {
        insert_into_target_section(selection.uri);
        show_mention_dialog.set(false);
    };

    let has_signer = *nostr_client::HAS_SIGNER.read();
    let can_submit = has_signer
        && !*saving.read()
        && !title.read().trim().is_empty()
        && !identifier.read().trim().is_empty()
        && !sections.read().is_empty();
    let sections_len = sections.read().len();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::LayersIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::LayersIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-indigo-500"),
            title: if is_editing { "Edit Publication".to_string() } else { "New Publication".to_string() },
            subtitle: Some("NKBIP-01 · Kind 30040/30041 · Structured book or documentation".to_string()),
            width: ComposerWidth::Studio,
            back_route: Some(crate::route_paths::publications_home().into()),
            submit_label: if is_editing { "Update Publication".to_string() } else { tr("common.publish") },
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *saving.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),
            draft_badge: draft_badge.read().clone(),
            header_actions: Some(rsx! {
                div { class: "flex items-center gap-2",
                    if has_signer {
                        button {
                            r#type: "button",
                            title: "Load or manage encrypted NIP-37 publication drafts",
                            class: "hidden sm:inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                            onclick: move |_| show_cloud_drafts.set(true),
                            CloudIcon { class: "w-3.5 h-3.5".to_string() }
                            {
                                let count = cloud_drafts.read().len();
                                if count > 0 {
                                    format!("Drafts ({count})")
                                } else {
                                    "Drafts".to_string()
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *saving_cloud_draft.read(),
                            title: "Save encrypted NIP-37 cloud draft",
                            class: "hidden sm:inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent transition cursor-pointer disabled:opacity-50",
                            onclick: save_cloud_draft,
                            FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                            if *saving_cloud_draft.read() { "Syncing…" } else { "Save Draft" }
                        }
                    }
                    ComposerSegmentedControl {
                        compact: true,
                        options: vec![
                            SegmentedOption::new("edit", "Edit"),
                            SegmentedOption::new("preview", "Preview"),
                        ],
                        value: if *show_preview.read() {
                            "preview".to_string()
                        } else {
                            "edit".to_string()
                        },
                        on_change: move |val| show_preview.set(val == "preview"),
                    }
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
                                    "You have newer unsaved publication edits stored locally for this work."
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
                                        author_name.set(draft_to_apply.author_name.clone());
                                        cover_image.set(draft_to_apply.cover_image.clone());
                                        pub_type.set(PublicationType::from_str(&draft_to_apply.pub_type));
                                        auto_update.set(AutoUpdate::from_str(&draft_to_apply.auto_update));
                                        version.set(draft_to_apply.version.clone());
                                        source_url.set(draft_to_apply.source_url.clone());
                                        published_on.set(draft_to_apply.published_on.clone());
                                        published_by.set(draft_to_apply.published_by.clone());
                                        collection.set(draft_to_apply.collection.clone());
                                        external_ids_text.set(draft_to_apply.external_ids_csv.clone());
                                        derivative_author.set(draft_to_apply.derivative_author.clone());
                                        derivative_source.set(draft_to_apply.derivative_source.clone());
                                        topics.set(draft_to_apply.topics.clone());
                                        sections.set(draft_to_apply.sections.clone());
                                        pending_local_draft.set(None);
                                        draft_badge.set(Some(ComposerDraftBadge::Saved("Local draft restored".to_string())));
                                    },
                                    "Restore Draft"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        let acc_discard = publication_draft_account_key(
                                            auth_store::get_pubkey().as_deref(),
                                        );
                                        PUB_DRAFT_STORE.clear(&[&acc_discard, &scope_discard]);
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

            if *show_preview.read() {
                ComposerCard {
                    title: Some("Live Publication Preview".to_string()),
                    div { class: "space-y-6",
                        if !cover_image.read().trim().is_empty() {
                            img {
                                src: "{cover_image}",
                                alt: "Cover preview",
                                class: "w-full max-h-72 object-cover rounded-2xl border border-border",
                            }
                        }
                        div { class: "space-y-2 border-b border-border/70 pb-4",
                            div { class: "flex items-center gap-2 flex-wrap",
                                span { class: "inline-block px-2.5 py-0.5 rounded-full text-xs font-medium bg-primary/12 text-primary capitalize",
                                    "{pub_type.read().as_str()}"
                                }
                                if !version.read().trim().is_empty() {
                                    span { class: "px-2 py-0.5 rounded-full text-xs font-mono bg-muted text-muted-foreground",
                                        "v{version}"
                                    }
                                }
                            }
                            h2 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold text-foreground",
                                if title.read().trim().is_empty() { "Untitled Publication" } else { "{title}" }
                            }
                            if !author_name.read().trim().is_empty() {
                                p { class: "text-sm text-muted-foreground", "By {author_name}" }
                            }
                            if !summary.read().trim().is_empty() {
                                p { class: "text-sm text-muted-foreground leading-relaxed", "{summary}" }
                            }
                        }
                        if sections.read().is_empty() {
                            p { class: "text-sm text-muted-foreground italic", "No sections added yet." }
                        } else {
                            div { class: "space-y-8",
                                for (idx, sec) in sections.read().iter().enumerate() {
                                    article { key: "prev-{idx}", class: "space-y-3 pb-6 border-b border-border/60 last:border-0",
                                        h3 { class: "nb-font-editorial text-xl font-bold text-foreground",
                                            if sec.title.trim().is_empty() {
                                                "Section {idx + 1}"
                                            } else {
                                                "{idx + 1}. {sec.title}"
                                            }
                                        }
                                        AsciiDocContent {
                                            content: sec.content.clone(),
                                            event_kind: Some(30041),
                                            title: Some(sec.title.clone()),
                                            enable_wikilinks: true,
                                            enable_book_links: true,
                                            enable_citations: true,
                                            prose_class: Some("nb-font-editorial".to_string()),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Publication Metadata".to_string()),
                    ComposerField { label: "Title".to_string(), required: true,
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "Publication title",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }
                    ComposerField {
                        label: "Identifier (d-tag)".to_string(),
                        required: true,
                        helper: if is_editing {
                            Some("Locked while editing so updates target the existing publication coordinate.".to_string())
                        } else {
                            None
                        },
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 disabled:opacity-60 disabled:cursor-not-allowed",
                            r#type: "text",
                            disabled: is_editing,
                            placeholder: "publication-identifier",
                            value: "{identifier}",
                            oninput: move |e| {
                                if !is_editing {
                                    auto_identifier.set(false);
                                    identifier.set(e.value());
                                }
                            },
                        }
                    }
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                        ComposerField { label: "Authors (comma-separated, optional role in parens)".to_string(),
                            input {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                placeholder: "Homer (author), Emily Wilson (translator)",
                                value: "{author_name}",
                                oninput: move |e| author_name.set(e.value()),
                            }
                        }
                        ComposerField { label: "Publication Type".to_string(),
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                value: "{pub_type.read().as_str()}",
                                onchange: move |e| pub_type.set(PublicationType::from_str(&e.value())),
                                option { value: "book", "Book" }
                                option { value: "illustrated", "Illustrated" }
                                option { value: "magazine", "Magazine" }
                                option { value: "documentation", "Documentation" }
                                option { value: "academic", "Academic" }
                                option { value: "blog", "Blog" }
                            }
                        }
                    }
                    ComposerField { label: "Summary (optional)".to_string(),
                        textarea {
                            class: "w-full h-24 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                            placeholder: "Brief abstract or book jacket summary…",
                            value: "{summary}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }
                    ComposerField { label: "Topics (t-tags)".to_string(),
                        ComposerTagChips { tags: topics }
                    }
                    ComposerField { label: "Cover Image (optional)".to_string(),
                        div { class: "space-y-2.5",
                            input {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "url",
                                placeholder: "https://example.com/cover.jpg or upload below",
                                value: "{cover_image}",
                                oninput: move |e| cover_image.set(e.value()),
                            }
                            MediaUploader {
                                accept: "image/*",
                                button_label: "Upload Cover to Blossom".to_string(),
                                on_upload: move |url: String| cover_image.set(url),
                            }
                        }
                    }
                }

                // Collapsible Advanced NKBIP-01 Metadata Card
                div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden",
                    button {
                        r#type: "button",
                        class: "w-full px-5 py-3.5 flex items-center justify-between text-left hover:bg-accent/40 transition cursor-pointer",
                        onclick: move |_| {
                            let cur = *show_advanced.peek();
                            show_advanced.set(!cur);
                        },
                        div {
                            h3 { class: "text-sm font-semibold text-foreground",
                                "Advanced NKBIP-01 Metadata"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Auto-update pinning, edition/version, ISBN/Wikidata IDs, source URL, publication date, derivative attribution"
                            }
                        }
                        ChevronDownIcon {
                            class: if *show_advanced.read() {
                                "w-4.5 h-4.5 text-muted-foreground transition-transform".to_string()
                            } else {
                                "w-4.5 h-4.5 text-muted-foreground transition-transform -rotate-90".to_string()
                            },
                        }
                    }
                    if *show_advanced.read() {
                        div { class: "p-5 border-t border-border/60 space-y-4",
                            div { class: "grid grid-cols-1 md:grid-cols-3 gap-4",
                                ComposerField { label: "Auto-Update Policy".to_string(),
                                    select {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        value: "{auto_update.read().as_str()}",
                                        onchange: move |e| auto_update.set(AutoUpdate::from_str(&e.value())),
                                        option { value: "no", "Pin exact versions (no)" }
                                        option { value: "ask", "Notify on newer revisions (ask)" }
                                        option { value: "yes", "Always load latest (yes)" }
                                    }
                                }
                                ComposerField { label: "Edition / Version".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        r#type: "text",
                                        placeholder: "1.0, KJV, 2nd Ed.",
                                        value: "{version}",
                                        oninput: move |e| version.set(e.value()),
                                    }
                                }
                                ComposerField { label: "Collection (C-tag)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        r#type: "text",
                                        placeholder: "e.g., bible, classics",
                                        value: "{collection}",
                                        oninput: move |e| collection.set(e.value()),
                                    }
                                }
                            }
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                ComposerField { label: "Published Date (ISO 8601)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm font-mono",
                                        r#type: "text",
                                        placeholder: "YYYY-MM-DD",
                                        value: "{published_on}",
                                        oninput: move |e| published_on.set(e.value()),
                                    }
                                }
                                ComposerField { label: "Publisher (published_by)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        r#type: "text",
                                        placeholder: "Publisher or imprint",
                                        value: "{published_by}",
                                        oninput: move |e| published_by.set(e.value()),
                                    }
                                }
                            }
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                ComposerField { label: "External IDs (i-tags, comma-separated)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm font-mono",
                                        r#type: "text",
                                        placeholder: "isbn:978…, wikidata:Q…",
                                        value: "{external_ids_text}",
                                        oninput: move |e| external_ids_text.set(e.value()),
                                    }
                                }
                                ComposerField { label: "Source URL (s-tag)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        r#type: "url",
                                        placeholder: "https://…",
                                        value: "{source_url}",
                                        oninput: move |e| source_url.set(e.value()),
                                    }
                                }
                            }
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                ComposerField { label: "Derivative Original Author (npub / hex)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm font-mono",
                                        r#type: "text",
                                        placeholder: "npub1… or 64-char hex",
                                        value: "{derivative_author}",
                                        oninput: move |e| derivative_author.set(e.value()),
                                    }
                                }
                                ComposerField { label: "Derivative Original Source (A / E coordinate)".to_string(),
                                    input {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm font-mono",
                                        r#type: "text",
                                        placeholder: "30040:pubkey:d-tag or event_id",
                                        value: "{derivative_source}",
                                        oninput: move |e| derivative_source.set(e.value()),
                                    }
                                }
                            }
                        }
                    }
                }

                ComposerCard {
                    title: Some(format!("Sections ({sections_len})")),
                    description: Some("Each section publishes as Kind 30041 with version-pinned `a` tags (`[\"a\", coord, relay, event_id]`) and relay-indexable `#w` backlinks.".to_string()),
                    header_right: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "px-3.5 py-1.5 text-xs font-semibold rounded-full bg-primary/12 text-primary hover:bg-primary/20 transition cursor-pointer",
                            onclick: add_section,
                            "+ Add Section"
                        }
                    }),

                    if sections.read().is_empty() {
                        div { class: "text-center py-10 text-sm text-muted-foreground border border-dashed border-border rounded-xl",
                            "No sections yet. Click “+ Add Section” to start writing chapters."
                        }
                    } else {
                        div { class: "space-y-4",
                            for (idx, section) in sections.read().iter().enumerate() {
                                SectionEditor {
                                    key: "{section.ui_key(idx)}",
                                    index: idx,
                                    total: sections_len,
                                    section: section.clone(),
                                    on_update: move |(i, updated): (usize, SectionDraft)| {
                                        let mut secs = sections.write();
                                        if i < secs.len() {
                                            secs[i] = updated;
                                        }
                                    },
                                    on_move: move |(i, delta): (usize, isize)| {
                                        let mut secs = sections.write();
                                        let target = i as isize + delta;
                                        if target >= 0 && (target as usize) < secs.len() {
                                            secs.swap(i, target as usize);
                                        }
                                    },
                                    on_remove: move |i: usize| {
                                        let mut secs = sections.write();
                                        if i < secs.len() {
                                            secs.remove(i);
                                        }
                                    },
                                    on_open_citation_picker: move |i: usize| {
                                        picker_target_idx.set(Some(i));
                                        show_citation_picker.set(true);
                                    },
                                    on_open_book_picker: move |i: usize| {
                                        picker_target_idx.set(Some(i));
                                        show_book_picker.set(true);
                                    },
                                    on_open_image_upload: move |i: usize| {
                                        picker_target_idx.set(Some(i));
                                        show_inline_image_upload.set(true);
                                    },
                                    on_open_mention_dialog: move |i: usize| {
                                        picker_target_idx.set(Some(i));
                                        show_mention_dialog.set(true);
                                    },
                                }
                            }
                        }
                    }
                }

                NostrPublishOptionsBar {
                    state: nostr_options,
                    caps: NostrOptionsCaps::LONGFORM,
                }
            }

            CitationPickerModal {
                show: show_citation_picker,
                on_select: handle_citation_select,
            }
            BookPickerModal {
                show: show_book_picker,
                on_select: handle_book_select,
            }
            NostrMentionDialog {
                open: show_mention_dialog,
                on_select: handle_mention_select,
            }
            ImageUploadDialog {
                open: show_inline_image_upload,
                on_insert: handle_inline_image_uploaded,
            }

            if *show_cloud_drafts.read() {
                Modal {
                    open: show_cloud_drafts,
                    title: Some("Publication Cloud Drafts (NIP-37)".to_string()),
                    size: Some(ModalSize::Lg),
                    on_close: move |_| show_cloud_drafts.set(false),
                    div { class: "space-y-4 p-4",
                        div { class: "flex items-center justify-between gap-2",
                            p { class: "text-xs text-muted-foreground",
                                "Encrypted drafts stored on your private relays (kind 31234 · target 30040)."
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
                                "No saved publication cloud drafts found."
                            }
                        } else {
                            div { class: "space-y-2 max-h-80 overflow-y-auto scrollbar-styled",
                                for draft in cloud_drafts.read().clone() {
                                    {
                                        let draft_load = draft.clone();
                                        let del_id = draft.identifier.clone();
                                        let display_title = if draft.title.trim().is_empty() {
                                            "Untitled Publication Draft".to_string()
                                        } else {
                                            draft.title.clone()
                                        };
                                        let sec_count = draft.sections.len();
                                        rsx! {
                                            div {
                                                key: "{draft.identifier}",
                                                class: "rounded-xl border border-border bg-card p-3 flex items-start justify-between gap-3",
                                                div { class: "min-w-0 flex-1 space-y-1",
                                                    div { class: "flex items-center gap-2",
                                                        span { class: "text-sm font-semibold text-foreground truncate", "{display_title}" }
                                                        span { class: "text-[11px] font-mono text-muted-foreground truncate", "{draft.identifier}" }
                                                    }
                                                    p { class: "text-xs text-muted-foreground",
                                                        "{sec_count} section(s) · {draft.pub_type}"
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
                                                            author_name.set(draft_load.author_name.clone());
                                                            cover_image.set(draft_load.cover_image.clone());
                                                            pub_type.set(PublicationType::from_str(&draft_load.pub_type));
                                                            auto_update.set(AutoUpdate::from_str(&draft_load.auto_update));
                                                            version.set(draft_load.version.clone());
                                                            source_url.set(draft_load.source_url.clone());
                                                            published_on.set(draft_load.published_on.clone());
                                                            published_by.set(draft_load.published_by.clone());
                                                            collection.set(draft_load.collection.clone());
                                                            external_ids_text.set(draft_load.external_ids_csv.clone());
                                                            derivative_author.set(draft_load.derivative_author.clone());
                                                            derivative_source.set(draft_load.derivative_source.clone());
                                                            topics.set(draft_load.topics.clone());
                                                            sections.set(draft_load.sections.clone());
                                                            active_cloud_draft_id.set(Some(draft_load.identifier.clone()));
                                                            draft_badge.set(Some(ComposerDraftBadge::Saved("Cloud draft loaded".to_string())));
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
                                                                match draft_store::delete_generic_draft(KIND_INDEX, &id_to_delete).await {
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

#[component]
fn SectionEditor(
    index: usize,
    total: usize,
    section: SectionDraft,
    on_update: EventHandler<(usize, SectionDraft)>,
    on_move: EventHandler<(usize, isize)>,
    on_remove: EventHandler<usize>,
    on_open_citation_picker: EventHandler<usize>,
    on_open_book_picker: EventHandler<usize>,
    on_open_image_upload: EventHandler<usize>,
    on_open_mention_dialog: EventHandler<usize>,
) -> Element {
    let mut expanded = use_signal(|| true);
    let mut section_content = use_signal(|| section.content.clone());
    let mut last_synced_content = use_signal(|| section.content.clone());
    let mut latest_props = use_signal(|| (index, section.clone()));

    use_effect(use_reactive((&index, &section), move |(idx, sec)| {
        let parent_content = sec.content.clone();
        latest_props.set((idx, sec));
        if *last_synced_content.peek() != parent_content {
            last_synced_content.set(parent_content.clone());
            if *section_content.peek() != parent_content {
                section_content.set(parent_content);
            }
        }
    }));

    use_effect(move || {
        let current = section_content.read().clone();
        if current == *last_synced_content.peek() {
            return;
        }
        last_synced_content.set(current.clone());
        let (idx, mut updated) = latest_props.peek().clone();
        updated.content = current;
        latest_props.set((idx, updated.clone()));
        on_update.call((idx, updated));
    });

    let can_up = index > 0;
    let can_down = index + 1 < total;
    let section_textarea_id = format!("pub-section-editor-{}", section.ui_key(index));

    rsx! {
        div { class: "border border-border/70 rounded-2xl overflow-hidden bg-background/60",
            div { class: "flex items-center justify-between gap-2 px-4 py-2.5 bg-muted/40",
                button {
                    r#type: "button",
                    class: "flex items-center gap-2 text-sm font-medium text-foreground cursor-pointer min-w-0 flex-1 text-left",
                    onclick: move |_| {
                        let cur = *expanded.peek();
                        expanded.set(!cur);
                    },
                    span { class: "text-muted-foreground tabular-nums shrink-0", "#{index + 1}" }
                    if section.title.trim().is_empty() {
                        span { class: "text-muted-foreground italic truncate", "Untitled Section" }
                    } else {
                        span { class: "truncate", "{section.title}" }
                    }
                }
                div { class: "flex items-center gap-1 shrink-0",
                    button {
                        r#type: "button",
                        disabled: !can_up,
                        title: "Move section up",
                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground disabled:opacity-30 cursor-pointer",
                        onclick: move |_| on_move.call((index, -1)),
                        ChevronUpIcon { class: "w-4 h-4".to_string() }
                    }
                    button {
                        r#type: "button",
                        disabled: !can_down,
                        title: "Move section down",
                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground disabled:opacity-30 cursor-pointer",
                        onclick: move |_| on_move.call((index, 1)),
                        ChevronDownIcon { class: "w-4 h-4".to_string() }
                    }
                    button {
                        r#type: "button",
                        class: "px-2 py-1 text-xs font-medium text-destructive hover:bg-destructive/10 rounded-lg transition cursor-pointer",
                        onclick: move |_| on_remove.call(index),
                        "Remove"
                    }
                }
            }
            if *expanded.read() {
                if section.is_preserved_only {
                    div { class: "p-4 space-y-2 text-xs text-muted-foreground",
                        p {
                            if let Some(ref reason) = section.preserved_reason {
                                "{reason}"
                            } else if section.identifier.starts_with("30040:") {
                                "Nested sub-index preserved verbatim on update."
                            } else {
                                "Existing section reference will be preserved verbatim on update (including relay hint & version pin)."
                            }
                        }
                        div { class: "font-mono text-[11px] break-all px-2.5 py-1.5 rounded-lg bg-muted/40 text-foreground",
                            "{section.identifier}"
                        }
                    }
                } else {
                    div { class: "p-4 space-y-4",
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            ComposerField { label: "Section Title".to_string(),
                                input {
                                    class: "w-full px-3.5 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    r#type: "text",
                                    placeholder: "Chapter title",
                                    value: "{section.title}",
                                    oninput: {
                                        let sec = section.clone();
                                        move |e| {
                                            let mut updated = sec.clone();
                                            updated.title = e.value();
                                            on_update.call((index, updated));
                                        }
                                    },
                                }
                            }
                            ComposerField { label: "Section Slug (optional d-tag)".to_string(),
                                input {
                                    class: "w-full px-3.5 py-2 bg-background border border-border rounded-xl font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    r#type: "text",
                                    placeholder: "Auto-derived from publication + index",
                                    value: "{section.identifier}",
                                    oninput: {
                                        let sec = section.clone();
                                        move |e| {
                                            let mut updated = sec.clone();
                                            updated.identifier = e.value();
                                            on_update.call((index, updated));
                                        }
                                    },
                                }
                            }
                        }
                        div { class: "space-y-1.5",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                label { class: "text-xs font-medium text-muted-foreground",
                                    "Content (AsciiDoc · supports [[wikilinks]], [[book::…]], [[citation::…]])"
                                }
                                div { class: "flex items-center gap-1.5",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 hover:bg-accent text-foreground transition cursor-pointer",
                                        onclick: move |_| on_open_citation_picker.call(index),
                                        BookmarkIcon { class: "w-3 h-3".to_string() }
                                        "Insert Citation"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 hover:bg-accent text-foreground transition cursor-pointer",
                                        onclick: move |_| on_open_book_picker.call(index),
                                        BookOpenIcon { class: "w-3 h-3".to_string() }
                                        "Insert Book Ref"
                                    }
                                }
                            }
                            div { style: "height: 360px;",
                                MarkdownEditor {
                                    content: section_content,
                                    min_height: 360,
                                    placeholder: "Write chapter prose in AsciiDoc or Markdown…".to_string(),
                                    show_toolbar: true,
                                    textarea_id: Some(section_textarea_id),
                                    on_image_upload_request: move |_| {
                                        on_open_image_upload.call(index);
                                    },
                                    on_mention_request: move |_| {
                                        on_open_mention_dialog.call(index);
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

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn publication_nip37_unsigned_event_roundtrip_and_legacy_fallback() {
        let draft = PublicationLocalDraft {
            title: "Decentralized Knowledge".to_string(),
            identifier: "decentralized-knowledge".to_string(),
            summary: "A short monograph.".to_string(),
            author_name: "Alice (author), Bob (editor)".to_string(),
            cover_image: "https://example.com/cover.png".to_string(),
            pub_type: "book".to_string(),
            auto_update: "ask".to_string(),
            version: "2.0".to_string(),
            source_url: "https://example.com/source".to_string(),
            published_on: "2026-01-01".to_string(),
            published_by: "Open Press".to_string(),
            collection: "monographs".to_string(),
            external_ids_csv: "isbn:9780000000001".to_string(),
            derivative_author: String::new(),
            derivative_source: String::new(),
            topics: vec!["nostr".to_string(), "knowledge".to_string()],
            sections: vec![SectionDraft {
                title: "Chapter 1".to_string(),
                identifier: "ch-1".to_string(),
                content: "== Chapter 1\n\nBody text.".to_string(),
                preserved_ref: None,
                is_preserved_only: false,
                ..Default::default()
            }],
            saved_at: 1_750_000_000,
        };

        let json = draft
            .to_unsigned_event_json("0000000000000000000000000000000000000000000000000000000000000001", 1_750_000_000)
            .unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(val["kind"], KIND_INDEX);
        assert_eq!(val["created_at"], 1_750_000_000);
        assert!(val["tags"].is_array());

        let restored = PublicationLocalDraft::from_draft_payload(
            "decentralized-knowledge",
            &json,
            1_750_000_000,
        )
        .unwrap();
        assert_eq!(restored.title, draft.title);
        assert_eq!(restored.identifier, draft.identifier);
        assert_eq!(restored.author_name, draft.author_name);
        assert_eq!(restored.collection, draft.collection);
        assert_eq!(restored.version, draft.version);
        assert_eq!(restored.topics, draft.topics);
        assert_eq!(restored.sections, draft.sections);

        // Legacy raw struct JSON still parses cleanly via fallback.
        let legacy_json = serde_json::to_string(&draft).unwrap();
        let legacy = PublicationLocalDraft::from_draft_payload(
            "decentralized-knowledge",
            &legacy_json,
            1_750_000_000,
        )
        .unwrap();
        assert_eq!(legacy.title, draft.title);
        assert_eq!(legacy.sections, draft.sections);
    }

    #[test]
    fn publication_composer_session_reset_on_logout_and_account_switch() {
        let acct_a = PublicationComposerSession {
            pubkey: Some("1111".repeat(16)),
            has_signer: true,
            session_gen: 1,
        };
        let acct_a_cold = PublicationComposerSession {
            pubkey: Some("1111".repeat(16)),
            has_signer: false,
            session_gen: 1,
        };
        let logged_out = PublicationComposerSession {
            pubkey: None,
            has_signer: false,
            session_gen: 2,
        };
        let acct_b = PublicationComposerSession {
            pubkey: Some("2222".repeat(16)),
            has_signer: true,
            session_gen: 2,
        };

        assert!(!should_reset_publication_composer_on_session_change(&acct_a_cold, &acct_a));
        assert!(should_reset_publication_composer_on_session_change(&acct_a, &logged_out));
        assert!(should_reset_publication_composer_on_session_change(&acct_a, &acct_a_cold));
        assert!(should_reset_publication_composer_on_session_change(&acct_a, &acct_b));
        assert_eq!(publication_draft_account_key(None), "anon");
        assert_ne!(
            publication_draft_account_key(acct_a.pubkey.as_deref()),
            publication_draft_account_key(acct_b.pubkey.as_deref())
        );
    }

    #[test]
    fn hydrate_section_draft_preserves_non_30041_third_party_and_unchanged_owned_chapters() {
        use nostr_sdk::prelude::{EventBuilder, Keys, Tag};

        let editor_keys = Keys::generate();
        let other_keys = Keys::generate();
        let editor_pk = editor_keys.public_key().to_hex();
        let other_pk = other_keys.public_key().to_hex();

        // 1. Owned kind 30041 chapter: editable, but reuses original ref verbatim while unchanged!
        let owned_ev = EventBuilder::new(Kind::Custom(KIND_CONTENT), "Original chapter body")
            .tags([
                Tag::identifier("ch-1"),
                Tag::custom("title", vec!["Chapter 1"]),
            ])
            .finalize(&editor_keys)
            .unwrap();
        let owned_sec = publication_store::parse_publication_section(&owned_ev).unwrap();
        let owned_ref = SectionReference {
            address: format!("{KIND_CONTENT}:{editor_pk}:ch-1"),
            relay_hint: Some("wss://kb.example.com".to_string()),
            event_id: Some(owned_ev.id.to_hex()),
        };
        let mut owned_draft = hydrate_section_draft(
            0,
            &owned_ref,
            Some(&owned_sec),
            None,
            Some(&editor_pk),
        );
        assert!(!owned_draft.is_preserved_only);
        assert_eq!(owned_draft.reusable_preserved_ref(), Some(&owned_ref));
        // Editing the chapter invalidates the baseline hash so ONLY dirty chapters republish.
        owned_draft.content.push_str("\n\nEdited paragraph.");
        assert_eq!(owned_draft.reusable_preserved_ref(), None);

        // 2. Third-party authored kind 30041 chapter: preserved-only with relay hint & pin intact!
        let third_party_ev = EventBuilder::new(Kind::Custom(KIND_CONTENT), "Guest chapter")
            .tags([
                Tag::identifier("guest-ch"),
                Tag::custom("title", vec!["Guest Chapter"]),
            ])
            .finalize(&other_keys)
            .unwrap();
        let third_party_sec = publication_store::parse_publication_section(&third_party_ev).unwrap();
        let third_party_ref = SectionReference {
            address: format!("{KIND_CONTENT}:{other_pk}:guest-ch"),
            relay_hint: Some("wss://guest.example.com".to_string()),
            event_id: Some(third_party_ev.id.to_hex()),
        };
        let third_party_draft = hydrate_section_draft(
            1,
            &third_party_ref,
            Some(&third_party_sec),
            None,
            Some(&editor_pk),
        );
        assert!(third_party_draft.is_preserved_only);
        assert_eq!(
            third_party_draft.reusable_preserved_ref(),
            Some(&third_party_ref)
        );

        // 3. Non-30041 leaf (e.g., kind 30818 wiki page authored even by the editor): preserved-only!
        let wiki_ev = EventBuilder::new(Kind::Custom(30818), "Wiki body")
            .tags([
                Tag::identifier("nostr"),
                Tag::custom("title", vec!["Nostr"]),
            ])
            .finalize(&editor_keys)
            .unwrap();
        let wiki_sec = publication_store::parse_publication_section(&wiki_ev).unwrap();
        let wiki_ref = SectionReference {
            address: format!("30818:{editor_pk}:nostr"),
            relay_hint: Some("wss://wiki.example.com".to_string()),
            event_id: Some(wiki_ev.id.to_hex()),
        };
        let wiki_draft = hydrate_section_draft(
            2,
            &wiki_ref,
            Some(&wiki_sec),
            None,
            Some(&editor_pk),
        );
        assert!(wiki_draft.is_preserved_only);
        assert_eq!(wiki_draft.reusable_preserved_ref(), Some(&wiki_ref));
    }

    #[test]
    fn format_book_insertion_avoids_double_wrapping() {
        assert_eq!(
            format_book_insertion("book::bible:genesis 2:4-9 | kjv"),
            "[[book::bible:genesis 2:4-9 | kjv]]"
        );
        assert_eq!(
            format_book_insertion("[[book::bible:genesis 2:4-9 | kjv]]"),
            "[[book::bible:genesis 2:4-9 | kjv]]"
        );
        assert_eq!(format_book_insertion("   "), "");
    }
}
