//! Publication Studio Composer (`/publications/new?:edit`)
//!
//! Creates and edits NKBIP-01 publications (`kind 30040` index + `kind 30041` sections):
//! - Fixed NKBIP-01 publish: `publish_publication_section` returns canonical `"30041:<pk>:<d>"` + 4th-element `event_id` version pinning, and `publish_publication_index_full` returns a canonical relay-hinted `naddr` and warms caches before redirecting.
//! - Live `AsciiDocContent` preview (with citations, `book::` links, and wikilinks).
//! - Crash-safe `LocalDraftStore` autosave + optional NIP-37 encrypted cloud draft sync (`kind 31234`).
//! - `NostrPublishOptionsBar` (`LONGFORM`), `ComposerTagChips`, `CitationPickerModal` & `BookPickerModal` buttons per section, section Up/Down reordering, `?edit=<naddr>` hydration, and collapsible Advanced Metadata card (`authors`+roles, `auto-update`, `version`, `i` IDs, `s` source URL, `published_on`, `published_by`, `collection`, derivative source).
use crate::components::composer::{
    ComposerCard, ComposerDraftBadge, ComposerField, ComposerSegmentedControl, ComposerShell,
    ComposerTagChips, ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar,
    SegmentedOption,
};
use crate::components::icons::{
    BookOpenIcon, BookmarkIcon, ChevronDownIcon, ChevronUpIcon, FileTextIcon,
};
use crate::components::{
    AsciiDocContent, BookPickerModal, BookSelection, CitationPickerModal, CitationSelection,
    MediaUploader,
};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::stores::content::draft_store;
use crate::stores::content::local_draft_store::{Draft, LocalDraftStore};
use crate::stores::publication_store::{
    self, AutoUpdate, PublicationIndexParams, PublicationType, SectionReference, KIND_INDEX,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip54::normalize_wiki_dtag;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SectionDraft {
    title: String,
    #[serde(default)]
    identifier: String,
    content: String,
    /// Original `SectionReference` preserved verbatim for unloaded sections or nested `30040` sub-indexes.
    #[serde(default)]
    preserved_ref: Option<SectionReference>,
    /// True when this entry represents an unloaded section or nested `30040` sub-index
    /// that must be preserved intact rather than overwritten with a blank `30041` section.
    #[serde(default)]
    is_preserved_only: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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

impl Draft for PublicationLocalDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

const PUB_DRAFT_STORE: LocalDraftStore<PublicationLocalDraft> =
    LocalDraftStore::new("publication_draft");

#[component]
pub fn PublicationNew(#[props(default)] edit: Option<String>) -> Element {
    let nav = use_navigator();
    let is_editing = edit.as_ref().is_some_and(|e| !e.trim().is_empty());
    let account_key = auth_store::get_pubkey().unwrap_or_else(|| "anon".to_string());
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
    let nostr_options = use_signal(NostrOptionsState::default);

    // Picker modal state scoped to the active section index.
    let mut picker_target_idx = use_signal(|| None::<usize>);
    let mut show_citation_picker = use_signal(|| false);
    let mut show_book_picker = use_signal(|| false);
    let hydrate_guard = use_stale_guard();

    // Hydrate from `?edit=<naddr>` or local draft store.
    let edit_for_effect = edit.clone();
    let acc_for_load = account_key.clone();
    let scope_for_load = draft_scope.clone();
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&edit_for_effect, &client_init),
        move |(edit_opt, init)| {
            if *hydrated.peek() {
                return;
            }
            if let Some(naddr_str) = edit_opt.filter(|s| !s.trim().is_empty()) {
                if !init {
                    return;
                }
                let token = hydrate_guard.bump();
                spawn(async move {
                    match publication_store::fetch_publication_tree(&naddr_str).await {
                        Ok(tree) => {
                            if hydrate_guard.is_stale(token) {
                                return;
                            }
                            let root = &tree.root;
                            title.set(root.title.clone());
                            identifier.set(root.d_tag.clone());
                            auto_identifier.set(false);
                            summary.set(root.summary.clone().unwrap_or_default());
                            let authors_str = root
                                .authors
                                .iter()
                                .map(|(n, r)| match r {
                                    Some(role) => format!("{n} ({role})"),
                                    None => n.clone(),
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            author_name.set(authors_str);
                            cover_image.set(root.cover_image.clone().unwrap_or_default());
                            pub_type.set(root.pub_type);
                            auto_update.set(root.auto_update);
                            version.set(root.version.clone().unwrap_or_default());
                            source_url.set(root.source_url.clone().unwrap_or_default());
                            published_on.set(root.published_on_str.clone().unwrap_or_default());
                            published_by.set(root.published_by.clone().unwrap_or_default());
                            collection.set(root.collection.clone().unwrap_or_default());
                            external_ids_text.set(root.external_ids.join(", "));
                            derivative_author.set(root.original_author.clone().unwrap_or_default());
                            derivative_source.set(root.original_event.clone().unwrap_or_default());
                            topics.set(root.topics.clone());

                            let mut drafts = Vec::new();
                            for sref in &root.section_addresses {
                                if let Some(sec) = tree.sections.get(&sref.address)
                                    && !sec.is_index
                                {
                                    drafts.push(SectionDraft {
                                        title: sec.title.clone(),
                                        identifier: sec.d_tag.clone(),
                                        content: sec.content.clone(),
                                        preserved_ref: Some(sref.clone()),
                                        is_preserved_only: false,
                                    });
                                } else {
                                    // Preserve unloaded sections and nested `30040` sub-indexes verbatim
                                    // so editing the root publication never silently drops them.
                                    let fallback_title = tree
                                        .nodes
                                        .get(&sref.address)
                                        .map(|n| n.title.clone())
                                        .unwrap_or_else(|| sref.address.clone());
                                    drafts.push(SectionDraft {
                                        title: fallback_title,
                                        identifier: sref.address.clone(),
                                        content: String::new(),
                                        preserved_ref: Some(sref.clone()),
                                        is_preserved_only: true,
                                    });
                                }
                            }
                            sections.set(drafts);
                            hydrated.set(true);
                        }
                        Err(e) => {
                            if !hydrate_guard.is_stale(token) {
                                error.set(Some(format!("Could not load publication for editing: {e}")));
                                hydrated.set(true);
                            }
                        }
                    }
                });
                return;
            }

            if let Some(saved) = PUB_DRAFT_STORE.read(&[&acc_for_load, &scope_for_load]) {
                title.set(saved.title);
                if !saved.identifier.is_empty() {
                    identifier.set(saved.identifier);
                    auto_identifier.set(false);
                }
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

    // Crash-safe local autosave.
    let acc_for_save = account_key.clone();
    let scope_for_save = draft_scope.clone();
    use_effect(move || {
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
        if !*hydrated.peek() {
            return;
        }
        if t.trim().is_empty() && secs.is_empty() {
            PUB_DRAFT_STORE.clear(&[&acc_for_save, &scope_for_save]);
            return;
        }
        PUB_DRAFT_STORE.save(
            &[&acc_for_save, &scope_for_save],
            &PublicationLocalDraft {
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
            },
        );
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
        let mut secs = sections.read().clone();
        secs.push(SectionDraft::default());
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
        saving_cloud_draft.set(true);
        draft_badge.set(Some(ComposerDraftBadge::Saving));
        spawn(async move {
            match serde_json::to_string(&snapshot) {
                Ok(json) => match draft_store::save_generic_draft(KIND_INDEX, &d_id, &json).await {
                    Ok(_) => {
                        draft_badge.set(Some(ComposerDraftBadge::Saved("Cloud draft".to_string())));
                    }
                    Err(e) => {
                        error.set(Some(format!("Cloud draft failed: {e}")));
                        draft_badge.set(Some(ComposerDraftBadge::Dirty));
                    }
                },
                Err(e) => {
                    error.set(Some(format!("Cloud draft serialize failed: {e}")));
                    draft_badge.set(Some(ComposerDraftBadge::Dirty));
                }
            }
            saving_cloud_draft.set(false);
        });
    };

    let acc_for_clear = account_key.clone();
    let scope_for_clear = draft_scope.clone();
    let handle_submit = use_callback(move |_: ()| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            error.set(Some("Client not initialized yet".to_string()));
            return;
        }
        if !*nostr_client::HAS_SIGNER.read() {
            error.set(Some("Sign in with a writable signer to publish".to_string()));
            return;
        }
        let title_val = title.read().clone();
        let identifier_val = identifier.read().clone();
        if title_val.trim().is_empty() {
            error.set(Some("Title is required".to_string()));
            return;
        }
        if identifier_val.trim().is_empty() {
            error.set(Some("Identifier is required".to_string()));
            return;
        }
        if sections.read().is_empty() {
            error.set(Some("Add at least one section".to_string()));
            return;
        }
        let summary_val = summary.read().clone();
        let author_val = author_name.read().clone();
        let cover_val = cover_image.read().clone();
        let type_val = *pub_type.read();
        let auto_update_val = *auto_update.read();
        let version_val = version.read().clone();
        let source_url_val = source_url.read().clone();
        let published_on_val = published_on.read().clone();
        let published_by_val = published_by.read().clone();
        let collection_val = collection.read().clone();
        let external_ids_val = external_ids_text.read().clone();
        let deriv_auth_val = derivative_author.read().clone();
        let deriv_src_val = derivative_source.read().clone();
        let topics_val = topics.read().clone();
        let sections_val = sections.read().clone();
        let pub_opts = nostr_options.read().to_publish_options();
        let acc_c = acc_for_clear.clone();
        let scope_c = scope_for_clear.clone();

        spawn(async move {
            saving.set(true);
            error.set(None);

            // 1. Publish edited sections as Kind 30041 while preserving unloaded / nested `30040` references verbatim.
            let mut section_refs: Vec<SectionReference> = Vec::new();
            for (idx, section) in sections_val.iter().enumerate() {
                if section.is_preserved_only
                    && let Some(ref orig_ref) = section.preserved_ref
                {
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
                match publication_store::publish_publication_section(
                    &sec_title,
                    &section.content,
                    Some(&sec_d),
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
                    unsaved.mark_saved(*content_hash.peek());
                    nav.push(crate::route_paths::publication_detail(&naddr));
                }
                Err(e) => {
                    error.set(Some(e));
                    saving.set(false);
                }
            }
        });
    });

    let handle_citation_select = move |sel: CitationSelection| {
        if let Some(idx) = *picker_target_idx.peek() {
            let mut secs = sections.write();
            if let Some(sec) = secs.get_mut(idx) {
                if !sec.content.is_empty() && !sec.content.ends_with([' ', '\n']) {
                    sec.content.push(' ');
                }
                sec.content.push_str(&sel.markup);
            }
        }
    };

    let handle_book_select = move |sel: BookSelection| {
        if let Some(idx) = *picker_target_idx.peek() {
            let mut secs = sections.write();
            if let Some(sec) = secs.get_mut(idx) {
                if !sec.content.is_empty() && !sec.content.ends_with([' ', '\n']) {
                    sec.content.push(' ');
                }
                sec.content.push_str(&format!("[[{}]]", sel.markup));
            }
        }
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
            submit_label: if is_editing { "Update Publication".to_string() } else { "Publish".to_string() },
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
                    ComposerField { label: "Identifier (d-tag)".to_string(), required: true,
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "publication-identifier",
                            value: "{identifier}",
                            oninput: move |e| {
                                auto_identifier.set(false);
                                identifier.set(e.value());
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
                                    key: "sec-ed-{idx}",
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
) -> Element {
    let mut expanded = use_signal(|| true);
    let can_up = index > 0;
    let can_down = index + 1 < total;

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
                            if section.identifier.starts_with("30040:") {
                                "Nested sub-index preserved verbatim on update."
                            } else {
                                "Existing section reference could not be loaded and will be preserved verbatim on update."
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
                            textarea {
                                class: "w-full h-52 px-3.5 py-2.5 bg-background border border-border rounded-xl font-mono text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                                placeholder: "Write chapter prose in AsciiDoc…",
                                value: "{section.content}",
                                oninput: {
                                    let sec = section.clone();
                                    move |e| {
                                        let mut updated = sec.clone();
                                        updated.content = e.value();
                                        on_update.call((index, updated));
                                    }
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}
