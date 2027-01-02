//! Article Editor Route
//!
//! Full-featured article editor with NIP-37 draft support, auto-save,
//! image upload, publish confirmation, and formatting toolbar.
use crate::components::icons::{ChevronRightAltIcon, PlusIcon, SpinnerIcon};
use crate::components::{
    ArticleCoverUploader, ComposerCard, ComposerDraftBadge, ComposerField, ComposerShell,
    ComposerTagChips, ComposerWidth, ImageInsertData, ImageUploadDialog, MarkdownEditor,
    MentionSelection, NostrMentionDialog, NostrOptionsCaps, NostrOptionsState,
    NostrPublishOptionsBar, PublishConfig, PublishConfirmDialog,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::auth_store;
use crate::stores::draft_store::{
    delete_draft, load_drafts, save_draft, ArticleDraft, DraftStatus, LoadedDraft,
};
use crate::utils::format_time_ago;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use crate::hooks::use_stale_guard::use_stale_guard;
/// Draft selection modal for when there are existing drafts
#[derive(Clone, Copy, PartialEq)]
enum EditorState {
    /// Loading drafts to check if any exist
    Loading,
    /// Showing draft selection
    SelectingDraft,
    /// Editing (new or loaded draft)
    Editing,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct ArticleComposerSession {
    pubkey: Option<String>,
    has_signer: bool,
    session_gen: u64,
}

fn should_reset_article_composer_on_session_change(
    prev: &ArticleComposerSession,
    next: &ArticleComposerSession,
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
pub fn ArticleNew(#[props(default)] edit: Option<String>) -> Element {
    let navigator = navigator();
    let edit_naddr = edit.filter(|s| !s.trim().is_empty());
    let is_editing_published = edit_naddr.is_some();
    let mut original_published_at = use_signal(|| None::<u64>);
    let edit_load_guard = use_stale_guard();
    let mut editor_state = use_signal(|| EditorState::Loading);
    let mut available_drafts = use_signal(Vec::<LoadedDraft>::new);
    let mut title = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut identifier = use_signal(String::new);
    let mut auto_identifier = use_signal(|| !is_editing_published);
    let mut cover_image = use_signal(String::new);
    let mut hashtags = use_signal(Vec::<String>::new);
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut draft_status = use_signal(|| DraftStatus::Clean);
    let mut loaded_draft_id = use_signal(|| Option::<String>::None);
    let mut last_auto_save = use_signal(|| 0u64);
    let auto_save_gen = use_stale_guard();
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut show_publish_dialog = use_signal(|| false);
    let mut show_mention_dialog = use_signal(|| false);
    let mut show_inline_image_upload = use_signal(|| false);
    let mut last_session = use_signal(|| ArticleComposerSession {
        pubkey: auth_store::AUTH_STATE.peek().pubkey.clone(),
        has_signer: *HAS_SIGNER.peek(),
        session_gen: auth_store::session_generation(),
    });
    let content_hash = use_memo(move || {
        let tags_str = hashtags.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &summary.read(),
            &content.read(),
            &identifier.read(),
            &cover_image.read(),
            &tags_str,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let mut is_dirty = unsaved.is_dirty;
    let mut last_saved_hash = unsaved.last_saved_hash;
    // Reset decrypted NIP-37 drafts and editor state on logout, signer detach, or
    // in-place account switch so Account A's drafts/body never leak into Account B.
    use_effect(move || {
        let next = ArticleComposerSession {
            pubkey: auth_store::AUTH_STATE.read().pubkey.clone(),
            has_signer: *HAS_SIGNER.read(),
            session_gen: auth_store::session_generation(),
        };
        let prev = last_session.peek().clone();
        if prev == next {
            return;
        }
        last_session.set(next.clone());
        if should_reset_article_composer_on_session_change(&prev, &next) {
            edit_load_guard.bump();
            auto_save_gen.bump();
            available_drafts.set(Vec::new());
            loaded_draft_id.set(None);
            original_published_at.set(None);
            title.set(String::new());
            summary.set(String::new());
            content.set(String::new());
            identifier.set(String::new());
            auto_identifier.set(!is_editing_published);
            cover_image.set(String::new());
            hashtags.set(Vec::new());
            draft_status.set(DraftStatus::Clean);
            last_auto_save.set(0);
            last_saved_hash.set(None);
            is_dirty.set(false);
            is_publishing.set(false);
            error_message.set(None);
            show_publish_dialog.set(false);
            editor_state.set(EditorState::Loading);
        }
    });
    use_effect(move || {
        let dirty = *is_dirty.read();
        let current_status = draft_status.read().clone();
        if dirty && !matches!(current_status, DraftStatus::Saving) {
            draft_status.set(DraftStatus::Dirty);
        }
    });
    let is_authenticated = use_memo(move || auth_store::AUTH_STATE.read().is_authenticated);
    let title_chars = title.read().chars().count();
    let content_chars = content.read().chars().count();
    let can_publish = title_chars > 0
        && content_chars > 0
        && !identifier.read().is_empty()
        && !*is_publishing.read()
        && *HAS_SIGNER.read();
    let edit_naddr_for_load = edit_naddr.clone();
    use_effect(move || {
        let _active_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
        let authed = *is_authenticated.read();
        let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *HAS_SIGNER.read();
        let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !authed || !client_ready {
            edit_load_guard.bump();
            return;
        }
        if let Some(ref naddr_str) = edit_naddr_for_load {
            let naddr_owned = naddr_str.clone();
            let session_gen = auth_store::session_generation();
            let stamp = edit_load_guard.bump();
            spawn(async move {
                match crate::utils::nips::nip19::parse_naddr(&naddr_owned) {
                    Ok(parsed) => {
                        match crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
                            parsed.kind,
                            parsed.pubkey,
                            parsed.identifier,
                            parsed.relay_hints,
                        )
                        .await
                        {
                            Ok(Some(event)) => {
                                if edit_load_guard.is_stale(stamp)
                                    || !auth_store::session_current(session_gen)
                                {
                                    return;
                                }
                                let t = crate::utils::article_meta::get_title(&event);
                                let sum = crate::utils::article_meta::get_summary(&event)
                                    .unwrap_or_default();
                                let img = crate::utils::article_meta::get_image(&event)
                                    .unwrap_or_default();
                                let id_slug = crate::utils::article_meta::get_identifier(&event)
                                    .unwrap_or_default();
                                let tags = crate::utils::article_meta::get_hashtags(&event);
                                let body = event.content.clone();
                                let pub_at = crate::utils::article_meta::get_published_at(&event);
                                let tags_joined = tags.join(",");
                                let hash = calculate_multi_hash(&[
                                    &t,
                                    &sum,
                                    &body,
                                    &id_slug,
                                    &img,
                                    &tags_joined,
                                ]);
                                title.set(t);
                                summary.set(sum);
                                content.set(body);
                                auto_identifier.set(false);
                                identifier.set(id_slug);
                                cover_image.set(img);
                                hashtags.set(tags);
                                original_published_at.set(Some(pub_at));
                                last_saved_hash.set(Some(hash));
                                is_dirty.set(false);
                                editor_state.set(EditorState::Editing);
                            }
                            Ok(None) => {
                                if !edit_load_guard.is_stale(stamp)
                                    && auth_store::session_current(session_gen)
                                {
                                    error_message
                                        .set(Some("Article to edit could not be found.".to_string()));
                                    editor_state.set(EditorState::Editing);
                                }
                            }
                            Err(e) => {
                                if !edit_load_guard.is_stale(stamp)
                                    && auth_store::session_current(session_gen)
                                {
                                    error_message
                                        .set(Some(format!("Failed to load article for editing: {e}")));
                                    editor_state.set(EditorState::Editing);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if !edit_load_guard.is_stale(stamp)
                            && auth_store::session_current(session_gen)
                        {
                            error_message.set(Some(format!("Invalid article address: {e}")));
                            editor_state.set(EditorState::Editing);
                        }
                    }
                }
            });
            return;
        }
        // Gate NIP-37 encrypted draft loading on signer + user relays readiness so
        // cold page loads never skip cloud drafts before the signer attaches.
        if !has_signer {
            edit_load_guard.bump();
            available_drafts.set(Vec::new());
            loaded_draft_id.set(None);
            return;
        }
        if !relays_ready {
            return;
        }
        let session_gen = auth_store::session_generation();
        let stamp = edit_load_guard.bump();
        spawn(async move {
            match load_drafts().await {
                Ok(drafts) => {
                    if edit_load_guard.is_stale(stamp)
                        || !auth_store::session_current(session_gen)
                        || !*HAS_SIGNER.peek()
                    {
                        return;
                    }
                    if drafts.is_empty() {
                        available_drafts.set(Vec::new());
                        editor_state.set(EditorState::Editing);
                    } else {
                        available_drafts.set(drafts);
                        editor_state.set(EditorState::SelectingDraft);
                    }
                }
                Err(e) => {
                    if edit_load_guard.is_stale(stamp)
                        || !auth_store::session_current(session_gen)
                        || !*HAS_SIGNER.peek()
                    {
                        return;
                    }
                    log::warn!("Failed to load drafts: {}", e);
                    editor_state.set(EditorState::Editing);
                }
            }
        });
    });
    use_effect(move || {
        if !*auto_identifier.read() {
            return;
        }
        let slug = title
            .read()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        if *identifier.peek() != slug {
            identifier.set(slug);
        }
    });
    use_effect(move || {
        let _active_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
        if !*HAS_SIGNER.read() {
            return;
        }
        if *draft_status.read() == DraftStatus::Saving {
            return;
        }
        if !*is_dirty.read() {
            return;
        }
        let title_val = title.read().clone();
        let identifier_val = identifier.read().clone();
        if title_val.is_empty() || identifier_val.is_empty() {
            return;
        }
        let now = crate::platform::timestamp::now_secs();
        let last_save = *last_auto_save.read();
        if now.saturating_sub(last_save) < 30 {
            return;
        }
        let draft = ArticleDraft {
            title: title_val,
            summary: summary.read().clone(),
            content: content.read().clone(),
            identifier: identifier_val,
            cover_image: cover_image.read().clone(),
            hashtags: hashtags.read().clone(),
            created_at: 0,
            updated_at: 0,
        };
        let saved_hash = *content_hash.read();
        let session_gen = auth_store::session_generation();
        last_auto_save.set(now);
        draft_status.set(DraftStatus::Saving);
        let save_gen = auto_save_gen.bump();
        spawn(async move {
            if !auth_store::session_current(session_gen) || !*HAS_SIGNER.peek() {
                return;
            }
            match save_draft(&draft).await {
                Ok(event_id) => {
                    if auto_save_gen.is_stale(save_gen)
                        || !auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    loaded_draft_id.set(Some(draft.identifier.clone()));
                    last_saved_hash.set(Some(saved_hash));
                    is_dirty.set(false);
                    draft_status.set(DraftStatus::Saved {
                        event_id,
                        saved_at: now,
                    });
                    log::info!("Draft auto-saved");
                }
                Err(e) => {
                    if auto_save_gen.is_stale(save_gen)
                        || !auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    log::error!("Failed to auto-save draft: {}", e);
                    draft_status.set(DraftStatus::Error(e));
                }
            }
        });
    });
    use_effect(move || {
        if !*is_authenticated.read() {
            navigator.push(crate::route_paths::home());
        }
    });
    let handle_close = move |_| {
        navigator.go_back();
    };
    let handle_save_draft = move |_| {
        if !*HAS_SIGNER.peek() {
            error_message.set(Some("Sign in with a signer to save drafts".to_string()));
            return;
        }
        let draft = ArticleDraft {
            title: title.peek().clone(),
            summary: summary.peek().clone(),
            content: content.peek().clone(),
            identifier: identifier.peek().clone(),
            cover_image: cover_image.peek().clone(),
            hashtags: hashtags.peek().clone(),
            created_at: 0,
            updated_at: 0,
        };
        if draft.title.is_empty() || draft.identifier.is_empty() {
            error_message.set(Some(
                "Title and identifier are required to save draft".to_string(),
            ));
            return;
        }
        let saved_hash = *content_hash.peek();
        let session_gen = auth_store::session_generation();
        let save_gen = auto_save_gen.bump();
        draft_status.set(DraftStatus::Saving);
        spawn(async move {
            if !auth_store::session_current(session_gen) || !*HAS_SIGNER.peek() {
                return;
            }
            let now = crate::platform::timestamp::now_secs();
            match save_draft(&draft).await {
                Ok(event_id) => {
                    if auto_save_gen.is_stale(save_gen)
                        || !auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    last_auto_save.set(now);
                    loaded_draft_id.set(Some(draft.identifier.clone()));
                    last_saved_hash.set(Some(saved_hash));
                    is_dirty.set(false);
                    draft_status.set(DraftStatus::Saved {
                        event_id,
                        saved_at: now,
                    });
                }
                Err(e) => {
                    if auto_save_gen.is_stale(save_gen)
                        || !auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    log::error!("Failed to save draft: {}", e);
                    draft_status.set(DraftStatus::Error(e.clone()));
                    error_message.set(Some(format!("Failed to save draft: {}", e)));
                }
            }
        });
    };
    let handle_publish_confirm = move |config: PublishConfig| {
        if !*HAS_SIGNER.peek() {
            error_message.set(Some("No signer available to publish article".to_string()));
            show_publish_dialog.set(false);
            return;
        }
        let title_val = title.peek().clone();
        let summary_val = summary.peek().clone();
        let content_val = content.peek().clone();
        let identifier_val = identifier.peek().clone();
        let cover_image_val = cover_image.peek().clone();
        let tags_vec = hashtags.peek().clone();
        let publish_opts = nostr_opts.peek().to_publish_options();
        let draft_id = loaded_draft_id.peek().clone();
        let preserved_published_at = *original_published_at.peek();
        let session_gen = auth_store::session_generation();
        let expected_pk = crate::stores::nostr_client::get_cached_pubkey().ok();
        is_publishing.set(true);
        error_message.set(None);
        show_publish_dialog.set(false);
        spawn(async move {
            if !auth_store::session_current(session_gen) || !*HAS_SIGNER.peek() {
                return;
            }
            match crate::stores::nostr_client::publish_article_with_options_and_published_at(
                title_val.clone(),
                summary_val.clone(),
                content_val.clone(),
                identifier_val.clone(),
                cover_image_val,
                tags_vec.clone(),
                publish_opts.clone(),
                preserved_published_at,
            )
            .await
            {
                Ok(result) => {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    let event_id = result.event_id.clone();
                    log::info!("Article published successfully: {}", event_id);
                    unsaved.mark_saved(*content_hash.peek());
                    if let Some(event) = result.event
                        && let Some(port) = nostrblue_core::lifecycle::engagement_port()
                    {
                        port.push_optimistic_event(event);
                    }
                    if let Some(ref id) = draft_id {
                        if !auth_store::session_current(session_gen) {
                            return;
                        }
                        if let Err(e) = delete_draft(id).await {
                            log::warn!("Failed to delete draft after publish: {}", e);
                        }
                        if !auth_store::session_current(session_gen) {
                            return;
                        }
                    }
                    if config.promote_to_feed || publish_opts.promote_to_feed {
                        if !auth_store::session_current(session_gen) {
                            return;
                        }
                        let Some(pubkey) = expected_pk else {
                            return;
                        };
                        let current_pk = crate::stores::nostr_client::get_cached_pubkey().ok();
                        if current_pk != Some(pubkey) {
                            return;
                        }
                        let naddr_str = {
                            use nostr::prelude::*;
                            let coord = Coordinate::new(Kind::LongFormTextNote, pubkey)
                                .identifier(identifier_val.clone());
                            let nip19_coord = Nip19Coordinate::new(coord, vec![]);
                            nip19_coord.to_bech32().unwrap_or_else(|_| event_id.clone())
                        };
                        if let Err(e) = crate::stores::nostr_client::promote_event_to_feed(
                            &format!("New article: {title_val}"),
                            &naddr_str,
                            &tags_vec,
                            publish_opts.content_warning.clone(),
                        )
                        .await
                        {
                            log::warn!("Failed to create promotion note: {}", e);
                        }
                        if !auth_store::session_current(session_gen) {
                            return;
                        }
                    }
                    is_publishing.set(false);
                    navigator.push(crate::route_paths::articles());
                }
                Err(e) => {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    log::error!("Failed to publish article: {}", e);
                    error_message.set(Some(format!("Failed to publish: {}", e)));
                    is_publishing.set(false);
                }
            }
        });
    };
    let mut handle_load_draft = move |draft: LoadedDraft| {
        let tags_joined = draft.draft.hashtags.join(",");
        let hash = calculate_multi_hash(&[
            &draft.draft.title,
            &draft.draft.summary,
            &draft.draft.content,
            &draft.draft.identifier,
            &draft.draft.cover_image,
            &tags_joined,
        ]);
        title.set(draft.draft.title);
        summary.set(draft.draft.summary);
        content.set(draft.draft.content);
        auto_identifier.set(false);
        identifier.set(draft.draft.identifier.clone());
        cover_image.set(draft.draft.cover_image);
        hashtags.set(draft.draft.hashtags);
        loaded_draft_id.set(Some(draft.draft.identifier));
        last_saved_hash.set(Some(hash));
        is_dirty.set(false);
        editor_state.set(EditorState::Editing);
    };
    let handle_new_article = move |_| {
        auto_identifier.set(true);
        editor_state.set(EditorState::Editing);
    };
    let handle_mention_select = move |selection: MentionSelection| {
        crate::components::markdown_editor::insert_at_cursor(
            &mut content.clone(),
            "md-editor-article-content",
            &format!(" {} ", selection.uri),
        );
        show_mention_dialog.set(false);
    };
    let handle_inline_image_uploaded = move |data: ImageInsertData| {
        crate::components::markdown_editor::insert_at_cursor(
            &mut content.clone(),
            "md-editor-article-content",
            &data.to_markdown(),
        );
    };
    if *editor_state.read() == EditorState::Loading && *HAS_SIGNER.read() {
        return rsx! {
            ComposerShell {
                action_icon: Some(rsx! { crate::components::icons::BookOpenIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::BookOpenIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-sky-500"),
                title: "Write Article".to_string(),
                subtitle: Some("NIP-23 · Kind 30023 · Encrypted NIP-37 drafts".to_string()),
                width: ComposerWidth::Compact,
                back_route: Some(crate::route_paths::articles().into()),
                div { class: "flex flex-col items-center justify-center py-20 gap-3",
                    SpinnerIcon { class: "w-7 h-7 animate-spin text-blue-500".to_string() }
                    p { class: "text-sm text-muted-foreground", "Loading encrypted NIP-37 drafts…" }
                }
            }
        };
    }
    if *editor_state.read() == EditorState::SelectingDraft && *HAS_SIGNER.read() {
        return rsx! {
            ComposerShell {
                action_icon: Some(rsx! { crate::components::icons::BookOpenIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::BookOpenIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-sky-500"),
                title: "Write Article".to_string(),
                subtitle: Some("NIP-23 · Encrypted NIP-37 drafts".to_string()),
                width: ComposerWidth::Compact,
                back_route: Some(crate::route_paths::articles().into()),
                ComposerCard {
                    title: Some("Continue editing or start fresh?".to_string()),
                    button {
                        r#type: "button",
                        class: "w-full p-4 border border-border rounded-2xl bg-background hover:border-blue-500/50 hover:bg-blue-500/5 transition text-left cursor-pointer",
                        onclick: handle_new_article,
                        div { class: "flex items-center gap-3",
                            span { class: "w-10 h-10 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center shrink-0",
                                PlusIcon { class: "w-5 h-5".to_string() }
                            }
                            div {
                                p { class: "font-semibold text-sm text-foreground", "Start new article" }
                                p { class: "text-xs text-muted-foreground", "Begin with a blank Markdown studio" }
                            }
                        }
                    }
                    div { class: "flex items-center gap-3 py-1",
                        div { class: "flex-1 border-t border-border" }
                        span { class: "text-xs text-muted-foreground", "or resume a NIP-37 draft" }
                        div { class: "flex-1 border-t border-border" }
                    }
                    div { class: "space-y-2.5",
                        for draft in available_drafts.read().iter() {
                            {
                                let draft_clone = draft.clone();
                                rsx! {
                                    button {
                                        key: "art-draft-{draft.draft.identifier}",
                                        r#type: "button",
                                        class: "w-full p-3.5 border border-border rounded-2xl bg-background hover:bg-accent transition text-left cursor-pointer",
                                        onclick: move |_| handle_load_draft(draft_clone.clone()),
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "min-w-0",
                                                p { class: "font-semibold text-sm text-foreground truncate", "{draft.draft.title}" }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Last edited {format_time_ago(draft.draft.updated_at)}"
                                                }
                                            }
                                            ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
    }

    let shell_draft_badge = match &*draft_status.read() {
        DraftStatus::Clean => None,
        DraftStatus::Dirty => Some(ComposerDraftBadge::Dirty),
        DraftStatus::Saving => Some(ComposerDraftBadge::Saving),
        DraftStatus::Saved { saved_at, .. } => Some(ComposerDraftBadge::Saved(format!(
            "Saved {}",
            format_time_ago(*saved_at)
        ))),
        DraftStatus::Error(_) => Some(ComposerDraftBadge::Dirty),
    };
    let is_saving_draft = matches!(*draft_status.read(), DraftStatus::Saving);
    let has_unsaved_draft = matches!(*draft_status.read(), DraftStatus::Dirty);
    let can_save_draft =
        !title.read().is_empty() && !identifier.read().is_empty() && *HAS_SIGNER.read();
    let preview_tags: Vec<Vec<String>> = {
        let mut t = Vec::new();
        if !identifier.read().trim().is_empty() {
            t.push(vec!["d".to_string(), identifier.read().trim().to_string()]);
        }
        if !title.read().trim().is_empty() {
            t.push(vec!["title".to_string(), title.read().trim().to_string()]);
        }
        for tag in hashtags.read().iter() {
            t.push(vec!["t".to_string(), tag.clone()]);
        }
        t
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::BookOpenIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::BookOpenIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-sky-500"),
            title: if is_editing_published {
                "Edit Article".to_string()
            } else {
                "Write Article".to_string()
            },
            subtitle: Some(if is_editing_published {
                "Updating published NIP-23 essay · original published_at date preserved".to_string()
            } else {
                "NIP-23 · Kind 30023 · Encrypted NIP-37 auto-drafts".to_string()
            }),
            width: ComposerWidth::Studio,
            back_route: Some(crate::route_paths::articles().into()),
            on_back: handle_close,
            submit_label: if is_editing_published {
                "Save Changes".to_string()
            } else {
                tr("common.publish")
            },
            submitting_label: if is_editing_published {
                "Saving…".to_string()
            } else {
                "Publishing…".to_string()
            },
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: move |_| show_publish_dialog.set(true),
            draft_badge: shell_draft_badge,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            header_actions: Some(rsx! {
                button {
                    r#type: "button",
                    class: if has_unsaved_draft && can_save_draft {
                        "px-3.5 py-1.5 text-xs font-semibold rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30 hover:bg-amber-500/25 transition flex items-center gap-1.5 cursor-pointer"
                    } else {
                        "px-3.5 py-1.5 text-xs font-medium rounded-full border border-border text-foreground hover:bg-accent transition disabled:opacity-45 disabled:cursor-not-allowed flex items-center gap-1.5 cursor-pointer"
                    },
                    disabled: is_saving_draft || !can_save_draft,
                    onclick: handle_save_draft,
                    if is_saving_draft {
                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                        "Saving…"
                    } else {
                        "Save Draft"
                    }
                }
            }),

            ComposerCard {
                title: Some("Article Metadata".to_string()),
                ComposerField {
                    label: "Title".to_string(),
                    required: true,
                    counter: Some(format!("{title_chars} chars")),
                    input {
                        r#type: "text",
                        class: "w-full px-4 py-3 bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 text-xl sm:text-2xl font-bold transition",
                        placeholder: "Enter article title",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                    ComposerField {
                        label: "Identifier (URL slug)".to_string(),
                        required: true,
                        helper: Some(if is_editing_published {
                            "Locked while editing so your existing naddr links and bookmarks stay intact.".to_string()
                        } else {
                            "Auto-generated d-tag for addressable NIP-23 updates.".to_string()
                        }),
                        input {
                            r#type: "text",
                            disabled: is_editing_published,
                            class: "w-full px-3.5 py-2 text-sm font-mono bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition disabled:opacity-60 disabled:cursor-not-allowed",
                            placeholder: "unique-article-identifier",
                            value: "{identifier}",
                            oninput: move |e| {
                                auto_identifier.set(false);
                                identifier.set(e.value());
                            },
                        }
                    }
                    ComposerField {
                        label: "Summary".to_string(),
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                            placeholder: "Brief description for article cards (optional)",
                            value: "{summary}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }
                }
                ComposerField {
                    label: "Cover Image".to_string(),
                    ArticleCoverUploader {
                        cover_url: cover_image,
                        label: "Upload Cover Image".to_string(),
                        show_url_input: true,
                    }
                }
                ComposerField {
                    label: "Hashtags".to_string(),
                    ComposerTagChips {
                        tags: hashtags,
                        placeholder: "Add article topics (e.g. nostr, bitcoin)…".to_string(),
                        suggestions: vec![
                            "nostr".to_string(),
                            "bitcoin".to_string(),
                            "technology".to_string(),
                            "writing".to_string(),
                        ],
                        disabled: *is_publishing.read(),
                    }
                }
            }

            ComposerCard {
                title: Some("Body (Markdown)".to_string()),
                header_right: Some(rsx! {
                    span { class: "text-xs text-muted-foreground tabular-nums", "{content_chars} chars" }
                }),
                div { style: "height: 600px;",
                    MarkdownEditor {
                        content,
                        min_height: 600,
                        placeholder: "Write your article content here… Markdown is supported.".to_string(),
                        show_toolbar: true,
                        textarea_id: Some("md-editor-article-content".to_string()),
                        on_image_upload_request: move |_| {
                            show_inline_image_upload.set(true);
                        },
                        on_mention_request: move |_| {
                            show_mention_dialog.set(true);
                        },
                    }
                }
            }

            ComposerCard {
                title: Some("Nostr Publishing Options".to_string()),
                NostrPublishOptionsBar {
                    state: nostr_opts,
                    caps: NostrOptionsCaps::LONGFORM,
                    event_kind: 30023,
                    preview_tags,
                    disabled: *is_publishing.read(),
                }
            }

            PublishConfirmDialog {
                open: show_publish_dialog,
                title: title.read().clone(),
                summary: summary.read().clone(),
                content: content.read().clone(),
                cover_image: cover_image.read().clone(),
                on_confirm: handle_publish_confirm,
                on_cancel: move |_| {},
                is_publishing: *is_publishing.read(),
            }
            NostrMentionDialog { open: show_mention_dialog, on_select: handle_mention_select }
            ImageUploadDialog {
                open: show_inline_image_upload,
                on_insert: handle_inline_image_uploaded,
            }
        }
    }
}
