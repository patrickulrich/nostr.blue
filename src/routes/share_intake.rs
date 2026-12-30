//! Unified OS Incoming Share Hub (`/share`, hosted in `chunk:extras`).
//!
//! Handles incoming shares from:
//! - Android `ACTION_SEND` / `ACTION_SEND_MULTIPLE` (via `PENDING_INCOMING_SHARE`)
//! - Web PWA `share_target` POST (via Service Worker `nostr-blue-share-v1` CacheStorage)
//! - Direct/fallback GET query parameters (`?title=&text=&url=`)
//!
//! Preserves payloads across sign-in flows, never uploads or publishes silently
//! on mount, previews staged media with properly revoked ObjectURLs, and routes
//! cleanly into Social (Note Composer), Photos (+ Story), Videos / Verts,
//! Blossom, Bookmarks (Web Bookmarks + Nostr Bookmarks), Highlights, or DMs.

use std::collections::HashMap;
use std::time::Duration;

use dioxus::prelude::*;
use nostrblue_core::prefs_types::AUTH_RESTORING;
use nostrblue_protocol::deep_links::{
    normalize_shared_text, NostrDeepLink, NostrEntityKind,
};
use nostrblue_ui::toast::{consume_toast, ToastOptions};

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookmarkIcon, CameraIcon, CheckCircleIcon,
    ChevronRightAltIcon, FileIcon, FilmIcon, FlowerIcon, GlobeIcon, LinkIcon, LockIcon, MailIcon,
    PenSquareIcon, SparklesIcon, SpinnerIcon, UploadIcon, VideoIcon, XIcon,
};
use crate::components::LoginModal;
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::ui::incoming_share::{
    self, IncomingSharePayload, ShareComposerSeed, MAX_DM_SHARE_FILE_BYTES, MAX_SHARE_FILE_BYTES,
    PENDING_INCOMING_SHARE,
};
use crate::stores::{auth_store, bookmarks, nostr_client, webbookmarks};
use crate::utils::format::format_bytes;

const MAX_PREVIEW_BYTES: usize = 25 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShareDest {
    OpenNostrLink { path: String },
    QuoteInNote { bech32: String },
    SaveNostrBookmark { reference: String },
    PhotoComposer,
    StoryComposer,
    VideoComposer,
    NoteComposer,
    WebBookmarkModal {
        url: String,
        title: Option<String>,
        description: Option<String>,
    },
    BlossomUpload,
    DirectMessage { disabled_reason: Option<String> },
    HighlightComposer { url: String, quote: String },
}

fn push_unique(list: &mut Vec<ShareDest>, item: ShareDest) {
    let same_kind = |a: &ShareDest, b: &ShareDest| {
        std::mem::discriminant(a) == std::mem::discriminant(b)
    };
    if !list.iter().any(|existing| same_kind(existing, &item)) {
        list.push(item);
    }
}

#[component]
pub fn ShareIntake(
    id: Option<String>,
    title: Option<String>,
    text: Option<String>,
    url: Option<String>,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();

    let mut payload = use_signal(|| Option::<IncomingSharePayload>::None);
    let mut loading_batch = use_signal(|| true);
    let mut load_error = use_signal(|| Option::<String>::None);
    let mut action_busy = use_signal(|| false);
    let mut action_error = use_signal(|| Option::<String>::None);
    let mut quick_saved_bookmark = use_signal(|| false);
    let mut saved_nostr_bookmark = use_signal(|| false);
    let mut show_login_modal = use_signal(|| false);
    let mut preview_urls = use_signal(HashMap::<String, String>::new);
    // Keep staged share files intact while the inline sign-in modal on `/share`
    // is open (including Read-Only -> signed-in upgrades).
    let preserve_share_guard = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new(
            None::<auth_store::PreserveStagedShareGuard>,
        ))
    });
    let guard_for_drop = preserve_share_guard.clone();
    let guard_for_auth_effect = preserve_share_guard.clone();
    let guard_for_open = preserve_share_guard.clone();
    let guard_for_close = preserve_share_guard;

    let hydrate_guard = use_stale_guard();
    let preview_guard = use_stale_guard();

    // Revoke any ObjectURL thumbnails and release the share-preservation guard
    // when leaving `/share`.
    use_drop(move || {
        *guard_for_drop.borrow_mut() = None;
        for url in preview_urls.peek().values() {
            crate::platform::download::revoke_object_url(Some(url));
        }
    });

    // Close inline login modal automatically once authentication completes.
    use_effect(move || {
        if auth_store::AUTH_STATE.read().is_authenticated && *show_login_modal.peek() {
            show_login_modal.set(false);
            *guard_for_auth_effect.borrow_mut() = None;
        }
    });

    // Hydrate share payload from PENDING_INCOMING_SHARE (Android / prior mount),
    // Web SW CacheStorage (`?id=...`), or GET query parameters (`?title=&text=&url=`).
    use_effect(use_reactive(
        (&id, &title, &text, &url),
        move |(id_opt, title_opt, text_opt, url_opt)| {
            let stamp = hydrate_guard.bump();
            loading_batch.set(true);
            load_error.set(None);
            action_error.set(None);
            quick_saved_bookmark.set(false);
            saved_nostr_bookmark.set(false);

            let title_opt = nostrblue_core::stores::ui::resolve_router_query_param(
                &["/share", "/share-target"],
                "title",
                title_opt,
            );
            let text_opt = nostrblue_core::stores::ui::resolve_router_query_param(
                &["/share", "/share-target"],
                "text",
                text_opt,
            );
            let url_opt = nostrblue_core::stores::ui::resolve_router_query_param(
                &["/share", "/share-target"],
                "url",
                url_opt,
            );

            let has_fresh_query = title_opt
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || text_opt
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || url_opt
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
            let id_trimmed = id_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            // Reuse an in-memory staged payload ONLY when it matches an explicit
            // `?id=` or when navigated bare without fresh GET query parameters
            // (e.g. Android JNI handoff to `/share`). Fresh GET query parameters
            // or a different `?id=` supersede and clean up any stale pending share.
            let existing = PENDING_INCOMING_SHARE.peek().clone();
            if let Some(p) = existing {
                if should_reuse_pending_share(&p.batch_id, id_trimmed.as_deref(), has_fresh_query) {
                    payload.set(Some(p));
                    loading_batch.set(false);
                    return;
                }
                *PENDING_INCOMING_SHARE.write() = None;
                spawn(async move {
                    p.cleanup_backing_storage().await;
                });
            }

            if let Some(share_id) = id_trimmed {
                spawn(async move {
                    match crate::platform::web_share_target::load_share_batch_meta(&share_id).await
                    {
                        Ok(Some(meta)) => {
                            if hydrate_guard.is_stale(stamp) {
                                return;
                            }
                            let loaded = IncomingSharePayload::from_web_batch(meta);
                            incoming_share::set_pending_incoming_share(loaded.clone());
                            payload.set(Some(loaded));
                            loading_batch.set(false);
                        }
                        Ok(None) => {
                            if hydrate_guard.is_stale(stamp) {
                                return;
                            }
                            let fallback = IncomingSharePayload::from_query_params(
                                title_opt, text_opt, url_opt,
                            );
                            if !fallback.is_empty() {
                                incoming_share::set_pending_incoming_share(fallback.clone());
                                payload.set(Some(fallback));
                            } else {
                                payload.set(None);
                                load_error.set(Some(
                                    "This shared item has expired or was already handled."
                                        .to_string(),
                                ));
                            }
                            loading_batch.set(false);
                        }
                        Err(err) => {
                            if hydrate_guard.is_stale(stamp) {
                                return;
                            }
                            let fallback = IncomingSharePayload::from_query_params(
                                title_opt, text_opt, url_opt,
                            );
                            if !fallback.is_empty() {
                                incoming_share::set_pending_incoming_share(fallback.clone());
                                payload.set(Some(fallback));
                            } else {
                                payload.set(None);
                                load_error.set(Some(err));
                            }
                            loading_batch.set(false);
                        }
                    }
                });
            } else {
                let fallback =
                    IncomingSharePayload::from_query_params(title_opt, text_opt, url_opt);
                if !fallback.is_empty() {
                    incoming_share::set_pending_incoming_share(fallback.clone());
                    payload.set(Some(fallback));
                } else {
                    payload.set(None);
                }
                loading_batch.set(false);
            }
        },
    ));

    // Lazily create bounded ObjectURL thumbnails for staged images/videos.
    let current_batch_id = payload.read().as_ref().map(|p| p.batch_id.clone());
    use_effect(use_reactive(&current_batch_id, move |_| {
        let stamp = preview_guard.bump();
        let old = std::mem::take(&mut *preview_urls.write());
        for url in old.values() {
            crate::platform::download::revoke_object_url(Some(url));
        }
        let Some(p) = payload.peek().clone() else {
            return;
        };
        let preview_candidates: Vec<_> = p
            .files
            .into_iter()
            .filter(|f| {
                f.is_usable()
                    && (f.is_image() || f.is_video())
                    && f.size_bytes <= MAX_PREVIEW_BYTES as u64
            })
            .take(8)
            .collect();
        if preview_candidates.is_empty() {
            return;
        }
        spawn(async move {
            for f in preview_candidates {
                if preview_guard.is_stale(stamp) {
                    return;
                }
                if let Ok(bytes) = f.read_bytes(MAX_PREVIEW_BYTES).await {
                    if preview_guard.is_stale(stamp) {
                        return;
                    }
                    if let Some(obj_url) =
                        crate::platform::download::create_object_url(&bytes, &f.mime_type)
                    {
                        preview_urls.write().insert(f.id.clone(), obj_url);
                    }
                }
            }
        });
    }));

    let handle_cancel = move |_| {
        if *action_busy.peek() {
            return;
        }
        let current = payload.peek().clone();
        *PENDING_INCOMING_SHARE.write() = None;
        payload.set(None);
        spawn(async move {
            if let Some(p) = current {
                p.cleanup_backing_storage().await;
            }
            if nav.can_go_back() {
                nav.go_back();
            } else {
                nav.replace(Route::Home {
                    list: String::new(),
                });
            }
        });
    };

    let auth_restoring = *AUTH_RESTORING.read();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let ready_to_publish = client_initialized && !auth_restoring && is_authenticated && has_signer;
    let current_payload = payload.read().clone();

    let execute_destination = use_callback(move |dest: ShareDest| {
        if *action_busy.peek() {
            return;
        }
        let Some(p) = payload.peek().clone() else {
            return;
        };
        action_busy.set(true);
        action_error.set(None);
        let toast_api = toast;

        spawn(async move {
            let normalized = normalize_shared_text(
                p.title.as_deref(),
                p.text.as_deref(),
                p.url.as_deref(),
            );

            match dest {
                ShareDest::OpenNostrLink { path } => {
                    p.cleanup_backing_storage().await;
                    *PENDING_INCOMING_SHARE.write() = None;
                    let (clean_path, invite_opt) =
                        nostrblue_protocol::deep_links::split_address_invite_from_path(&path);
                    if let Some((addr, code)) = invite_opt {
                        nostrblue_core::stores::ui::set_pending_group_invite(&addr, code);
                    }
                    nav.replace(NavigationTarget::<String>::Internal(clean_path));
                }
                ShareDest::QuoteInNote { bech32 } => {
                    p.cleanup_backing_storage().await;
                    *PENDING_INCOMING_SHARE.write() = None;
                    nav.replace(Route::NoteNew {
                        quote: Some(bech32),
                    });
                }
                ShareDest::SaveNostrBookmark { reference } => {
                    match bookmarks::bookmark_event(reference).await {
                        Ok(()) => {
                            p.cleanup_backing_storage().await;
                            *PENDING_INCOMING_SHARE.write() = None;
                            saved_nostr_bookmark.set(true);
                            toast_api.success(
                                "Saved to Nostr Bookmarks".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(3)),
                            );
                            nav.replace(Route::Bookmarks {});
                        }
                        Err(err) => {
                            action_error.set(Some(format!("Failed to save bookmark: {err}")));
                        }
                    }
                }
                ShareDest::PhotoComposer => {
                    let image_only_payload = IncomingSharePayload {
                        files: p
                            .files
                            .iter()
                            .filter(|f| f.is_image())
                            .cloned()
                            .collect(),
                        ..p.clone()
                    };
                    let (files, errs) = image_only_payload
                        .materialize_files(MAX_SHARE_FILE_BYTES)
                        .await;
                    if files.is_empty() {
                        action_error.set(Some(
                            errs.first()
                                .cloned()
                                .unwrap_or_else(|| "No readable image files found.".to_string()),
                        ));
                    } else {
                        if !errs.is_empty() {
                            toast_api.info(
                                format!("Skipped {} file(s): {}", errs.len(), errs[0]),
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                        let caption = (!normalized.composed_note_body.trim().is_empty())
                            .then_some(normalized.composed_note_body);
                        incoming_share::set_pending_share_seed(ShareComposerSeed::Photo {
                            title: normalized.title,
                            caption,
                            files,
                        });
                        p.cleanup_backing_storage().await;
                        *PENDING_INCOMING_SHARE.write() = None;
                        nav.replace(Route::PhotoNew {});
                    }
                }
                ShareDest::StoryComposer => {
                    let (files, errs) = p.materialize_files(MAX_SHARE_FILE_BYTES).await;
                    if let Some(file) = files.into_iter().next() {
                        let caption = (!normalized.composed_note_body.trim().is_empty())
                            .then_some(normalized.composed_note_body);
                        incoming_share::set_pending_share_seed(ShareComposerSeed::Story {
                            caption,
                            file,
                        });
                        p.cleanup_backing_storage().await;
                        *PENDING_INCOMING_SHARE.write() = None;
                        nav.replace(Route::StoryNew {});
                    } else {
                        action_error.set(Some(
                            errs.first()
                                .cloned()
                                .unwrap_or_else(|| "Unable to load shared media.".to_string()),
                        ));
                    }
                }
                ShareDest::VideoComposer => {
                    let video_only = IncomingSharePayload {
                        files: p
                            .files
                            .iter()
                            .filter(|f| f.is_video())
                            .take(1)
                            .cloned()
                            .collect(),
                        ..p.clone()
                    };
                    let (files, errs) = video_only.materialize_files(MAX_SHARE_FILE_BYTES).await;
                    if let Some(file) = files.into_iter().next() {
                        let desc = (!normalized.composed_note_body.trim().is_empty())
                            .then_some(normalized.composed_note_body);
                        incoming_share::set_pending_share_seed(ShareComposerSeed::Video {
                            title: normalized.title,
                            description: desc,
                            file,
                            portrait_hint: false,
                        });
                        p.cleanup_backing_storage().await;
                        *PENDING_INCOMING_SHARE.write() = None;
                        nav.replace(Route::VideoNewLandscape {});
                    } else {
                        action_error.set(Some(
                            errs.first()
                                .cloned()
                                .unwrap_or_else(|| "Unable to load shared video.".to_string()),
                        ));
                    }
                }
                ShareDest::NoteComposer => {
                    let (files, errs) = p.materialize_files(MAX_SHARE_FILE_BYTES).await;
                    if !errs.is_empty() {
                        toast_api.info(
                            format!("Skipped {} file(s): {}", errs.len(), errs[0]),
                            ToastOptions::new().duration(Duration::from_secs(4)),
                        );
                    }
                    incoming_share::set_pending_share_seed(ShareComposerSeed::Note {
                        text: normalized.composed_note_body,
                        files,
                    });
                    p.cleanup_backing_storage().await;
                    *PENDING_INCOMING_SHARE.write() = None;
                    nav.replace(Route::NoteNew { quote: None });
                }
                ShareDest::WebBookmarkModal {
                    url,
                    title,
                    description,
                } => {
                    incoming_share::set_pending_share_seed(ShareComposerSeed::WebBookmark {
                        url,
                        title,
                        description,
                    });
                    p.cleanup_backing_storage().await;
                    *PENDING_INCOMING_SHARE.write() = None;
                    nav.replace(Route::WebBookmarks {});
                }
                ShareDest::BlossomUpload => {
                    let (files, errs) = p.materialize_files(MAX_SHARE_FILE_BYTES).await;
                    if files.is_empty() {
                        action_error.set(Some(
                            errs.first()
                                .cloned()
                                .unwrap_or_else(|| "No readable files to upload.".to_string()),
                        ));
                    } else {
                        if !errs.is_empty() {
                            toast_api.info(
                                format!("Skipped {} file(s): {}", errs.len(), errs[0]),
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                        incoming_share::set_pending_share_seed(ShareComposerSeed::Blossom {
                            files,
                        });
                        p.cleanup_backing_storage().await;
                        *PENDING_INCOMING_SHARE.write() = None;
                        nav.replace(Route::BlossomPage {});
                    }
                }
                ShareDest::DirectMessage { .. } => {
                    let (files, errs) = p.materialize_files(MAX_DM_SHARE_FILE_BYTES).await;
                    let text_opt = (!normalized.composed_note_body.trim().is_empty())
                        .then_some(normalized.composed_note_body);
                    if text_opt.is_none() && files.is_empty() {
                        action_error.set(Some(
                            errs.first().cloned().unwrap_or_else(|| {
                                "Encrypted DMs support files up to 25 MB.".to_string()
                            }),
                        ));
                    } else {
                        if !errs.is_empty() {
                            toast_api.info(
                                format!(
                                    "Skipped {} file(s) over the 25 MB DM limit",
                                    errs.len()
                                ),
                                ToastOptions::new().duration(Duration::from_secs(4)),
                            );
                        }
                        incoming_share::set_pending_share_seed(
                            ShareComposerSeed::DirectMessage {
                                text: text_opt,
                                files,
                            },
                        );
                        p.cleanup_backing_storage().await;
                        *PENDING_INCOMING_SHARE.write() = None;
                        nav.replace(Route::DMs {});
                    }
                }
                ShareDest::HighlightComposer { url, quote } => {
                    p.cleanup_backing_storage().await;
                    *PENDING_INCOMING_SHARE.write() = None;
                    nav.replace(Route::HighlightNew {
                        url: Some(nostrblue_protocol::deep_links::encode_route_field_param(&url)),
                        quote: Some(nostrblue_protocol::deep_links::encode_route_field_param(
                            &quote,
                        )),
                        source_addr: None,
                        source_event: None,
                    });
                }
            }

            action_busy.set(false);
        });
    });

    let handle_quick_save_web_bookmark = use_callback(
        move |(bookmark_url, bookmark_title, bookmark_desc): (
            String,
            Option<String>,
            Option<String>,
        )| {
            if *action_busy.peek() {
                return;
            }
            let current = payload.peek().clone();
            action_busy.set(true);
            action_error.set(None);
            let toast_api = toast;
            spawn(async move {
                match webbookmarks::add_webbookmark(
                    bookmark_url,
                    bookmark_title,
                    bookmark_desc,
                    None,
                    None,
                    Vec::new(),
                )
                .await
                {
                    Ok(()) => {
                        if let Some(p) = current {
                            p.cleanup_backing_storage().await;
                        }
                        *PENDING_INCOMING_SHARE.write() = None;
                        quick_saved_bookmark.set(true);
                        toast_api.success(
                            "Web Bookmark saved".to_string(),
                            ToastOptions::new().duration(Duration::from_secs(3)),
                        );
                        nav.replace(Route::WebBookmarks {});
                    }
                    Err(err) => {
                        action_error.set(Some(format!("Quick save failed: {err}")));
                    }
                }
                action_busy.set(false);
            });
        },
    );

    rsx! {
        div { class: "min-h-screen bg-background flex flex-col pb-24",
            // Unified 52px frosted sticky header (`has_custom_mobile_header`)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "max-w-2xl mx-auto h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Cancel share",
                            class: "p-1.5 -ml-1 rounded-full hover:bg-accent text-foreground transition cursor-pointer shrink-0",
                            onclick: handle_cancel,
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        h1 { class: "text-base font-bold tracking-tight text-foreground truncate",
                            "Share to nostr.blue"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                        onclick: handle_cancel,
                        "Cancel"
                    }
                }
            }

            div { class: "max-w-2xl w-full mx-auto px-4 py-5 space-y-5 flex-1",
                if *loading_batch.read() {
                    div { class: "py-16 flex flex-col items-center justify-center gap-3 text-center",
                        div { class: "w-12 h-12 rounded-full nb-orb-surface text-primary flex items-center justify-center",
                            SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                        }
                        p { class: "text-sm font-medium text-foreground", "Preparing shared content…" }
                    }
                } else if let Some(ref p) = current_payload {
                    {
                        let normalized = normalize_shared_text(
                            p.title.as_deref(),
                            p.text.as_deref(),
                            p.url.as_deref(),
                        );
                        let usable_files = p.usable_files();
                        let file_errors: Vec<String> = p
                            .files
                            .iter()
                            .filter_map(|f| f.error.as_ref().map(|e| format!("{}: {e}", f.name)))
                            .collect();
                        let image_count = usable_files.iter().filter(|f| f.is_image()).count();
                        let video_count = usable_files.iter().filter(|f| f.is_video()).count();
                        let all_images = !usable_files.is_empty() && image_count == usable_files.len();
                        let has_video = video_count > 0;
                        let has_files = !usable_files.is_empty();
                        let dm_oversized = usable_files
                            .iter()
                            .filter(|f| f.size_bytes > MAX_DM_SHARE_FILE_BYTES as u64)
                            .count();
                        let dm_usable = usable_files.len().saturating_sub(dm_oversized);
                        let dm_disabled_reason = if has_files
                            && dm_usable == 0
                            && normalized.composed_note_body.trim().is_empty()
                        {
                            Some("Shared files exceed the 25 MB encrypted DM limit".to_string())
                        } else {
                            None
                        };

                        // Build context-ranked destinations list.
                        let mut dests: Vec<ShareDest> = Vec::new();
                        if let Some(NostrDeepLink::Address {
                            ref address,
                            ref entity_kind,
                            ..
                        }) = normalized.detected_nostr_uri
                        {
                            if let Some(path) = normalized
                                .detected_nostr_uri
                                .as_ref()
                                .and_then(|d| d.to_internal_path())
                            {
                                push_unique(&mut dests, ShareDest::OpenNostrLink { path });
                            }
                            if entity_kind.is_quotable() {
                                push_unique(
                                    &mut dests,
                                    ShareDest::QuoteInNote {
                                        bech32: address.clone(),
                                    },
                                );
                            }
                            if entity_kind.is_bookmarkable() {
                                let reference = match entity_kind {
                                    NostrEntityKind::Event { event_id_hex } => event_id_hex.clone(),
                                    NostrEntityKind::Coordinate {
                                        kind,
                                        pubkey_hex,
                                        identifier,
                                    } => format!("{kind}:{pubkey_hex}:{identifier}"),
                                    NostrEntityKind::Profile { .. } => String::new(),
                                };
                                if !reference.is_empty() {
                                    push_unique(
                                        &mut dests,
                                        ShareDest::SaveNostrBookmark { reference },
                                    );
                                }
                            }
                        }

                        if all_images {
                            push_unique(&mut dests, ShareDest::PhotoComposer);
                            push_unique(&mut dests, ShareDest::NoteComposer);
                            push_unique(&mut dests, ShareDest::BlossomUpload);
                            push_unique(
                                &mut dests,
                                ShareDest::DirectMessage {
                                    disabled_reason: dm_disabled_reason.clone(),
                                },
                            );
                            if usable_files.len() == 1 {
                                push_unique(&mut dests, ShareDest::StoryComposer);
                            }
                        } else if has_video {
                            push_unique(&mut dests, ShareDest::VideoComposer);
                            if usable_files.len() == 1 {
                                push_unique(&mut dests, ShareDest::StoryComposer);
                            }
                            push_unique(&mut dests, ShareDest::NoteComposer);
                            push_unique(&mut dests, ShareDest::BlossomUpload);
                            push_unique(
                                &mut dests,
                                ShareDest::DirectMessage {
                                    disabled_reason: dm_disabled_reason.clone(),
                                },
                            );
                        } else if has_files {
                            push_unique(&mut dests, ShareDest::BlossomUpload);
                            if image_count > 0 {
                                push_unique(&mut dests, ShareDest::PhotoComposer);
                            }
                            push_unique(
                                &mut dests,
                                ShareDest::DirectMessage {
                                    disabled_reason: dm_disabled_reason.clone(),
                                },
                            );
                            push_unique(&mut dests, ShareDest::NoteComposer);
                        } else if let Some(ref ext_url) = normalized.extracted_url {
                            push_unique(&mut dests, ShareDest::NoteComposer);
                            push_unique(
                                &mut dests,
                                ShareDest::WebBookmarkModal {
                                    url: ext_url.clone(),
                                    title: normalized.bookmark_title.clone(),
                                    description: normalized.bookmark_description.clone(),
                                },
                            );
                            push_unique(
                                &mut dests,
                                ShareDest::DirectMessage {
                                    disabled_reason: None,
                                },
                            );
                            if let Some(quote_txt) = normalized
                                .bookmark_description
                                .clone()
                                .or_else(|| {
                                    normalized
                                        .bookmark_title
                                        .clone()
                                        .filter(|t| t.chars().count() >= 12)
                                })
                            {
                                push_unique(
                                    &mut dests,
                                    ShareDest::HighlightComposer {
                                        url: ext_url.clone(),
                                        quote: quote_txt,
                                    },
                                );
                            }
                        } else {
                            push_unique(&mut dests, ShareDest::NoteComposer);
                            push_unique(
                                &mut dests,
                                ShareDest::DirectMessage {
                                    disabled_reason: None,
                                },
                            );
                        }

                        // Ensure shared URLs accompanying media also offer Web Bookmark.
                        if has_files
                            && let Some(ref ext_url) = normalized.extracted_url
                        {
                            push_unique(
                                &mut dests,
                                ShareDest::WebBookmarkModal {
                                    url: ext_url.clone(),
                                    title: normalized.bookmark_title.clone(),
                                    description: normalized.bookmark_description.clone(),
                                },
                            );
                        }

                        let previews_map = preview_urls.read().clone();

                        rsx! {
                            // Payload Preview Card
                            div { class: "rounded-2xl border border-border bg-card p-4 space-y-3 shadow-xs",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                        "Shared Content"
                                    }
                                    if has_files {
                                        span { class: "px-2 py-0.5 rounded-full bg-muted text-[11px] font-medium text-foreground",
                                            "{usable_files.len()} file(s)"
                                        }
                                    }
                                }

                                if let Some(ref t) = normalized.title {
                                    p { class: "text-sm font-semibold text-foreground break-words", "{t}" }
                                }
                                if let Some(ref u) = normalized.extracted_url {
                                    div { class: "flex items-center gap-2 px-3 py-2 rounded-xl bg-muted/60 border border-border/60 text-xs text-primary break-all",
                                        LinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { "{u}" }
                                    }
                                }
                                if let Some(ref body) = normalized.text {
                                    if normalized.extracted_url.as_deref() != Some(body.as_str()) {
                                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap break-words max-h-40 overflow-y-auto scrollbar-styled",
                                            "{body}"
                                        }
                                    }
                                }
                                if let Some(NostrDeepLink::Address { ref address, .. }) = normalized.detected_nostr_uri {
                                    div { class: "flex items-center gap-2 px-3 py-2 rounded-xl bg-primary/10 border border-primary/25 text-xs text-primary font-mono break-all",
                                        GlobeIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { "nostr:{address}" }
                                    }
                                }

                                if !p.files.is_empty() {
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2.5 pt-1",
                                        for f in p.files.iter() {
                                            {
                                                let thumb = previews_map.get(&f.id).cloned();
                                                let size_lbl = format_bytes(
                                                    f.size_bytes.min(usize::MAX as u64) as usize,
                                                );
                                                let over_dm = f.size_bytes > MAX_DM_SHARE_FILE_BYTES as u64;
                                                rsx! {
                                                    div {
                                                        key: "sf-{f.id}",
                                                        class: "rounded-xl border border-border bg-muted/30 overflow-hidden flex flex-col",
                                                        div { class: "aspect-[4/3] bg-muted flex items-center justify-center overflow-hidden relative",
                                                            if let Some(ref src) = thumb {
                                                                if f.is_video() {
                                                                    video {
                                                                        src: "{src}",
                                                                        class: "w-full h-full object-cover",
                                                                        muted: true,
                                                                        "playsinline": "true",
                                                                    }
                                                                } else {
                                                                    img {
                                                                        src: "{src}",
                                                                        alt: "{f.name}",
                                                                        class: "w-full h-full object-cover",
                                                                    }
                                                                }
                                                            } else if f.is_video() {
                                                                VideoIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                                                            } else if f.is_image() {
                                                                CameraIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                                                            } else {
                                                                FileIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                                                            }
                                                            if over_dm && f.error.is_none() {
                                                                span {
                                                                    class: "absolute bottom-1.5 right-1.5 px-1.5 py-0.5 rounded bg-background/85 text-[10px] font-semibold text-amber-600 dark:text-amber-400",
                                                                    title: "Exceeds 25 MB encrypted DM limit",
                                                                    ">25 MB"
                                                                }
                                                            }
                                                        }
                                                        div { class: "p-2 space-y-0.5",
                                                            p { class: "text-xs font-medium text-foreground truncate", "{f.name}" }
                                                            p { class: "text-[11px] text-muted-foreground truncate",
                                                                if let Some(ref err) = f.error {
                                                                    span { class: "text-destructive", "{err}" }
                                                                } else {
                                                                    "{size_lbl} · {f.mime_type}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if !file_errors.is_empty() {
                                    div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-xs flex items-start gap-2",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        div { class: "space-y-0.5",
                                            p { class: "font-semibold", "Some files could not be attached" }
                                            for msg in file_errors.iter() {
                                                p { "{msg}" }
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(ref err) = *action_error.read() {
                                div {
                                    role: "alert",
                                    class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2 min-w-0",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "{err}" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-full hover:bg-destructive/10 cursor-pointer shrink-0",
                                        onclick: move |_| action_error.set(None),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }

                            // Session restoration / Sign-in gate (preserves staged share!)
                            if auth_restoring || !client_initialized {
                                div { class: "p-3.5 rounded-2xl border border-border bg-card flex items-center gap-3 text-xs text-muted-foreground",
                                    SpinnerIcon { class: "w-4 h-4 animate-spin text-primary shrink-0".to_string() }
                                    span { "Restoring your session… Your shared content is kept ready." }
                                }
                            } else if !is_authenticated {
                                div { class: "rounded-2xl border border-primary/30 bg-primary/8 p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                                    div { class: "flex items-start gap-3 min-w-0",
                                        div { class: "w-9 h-9 rounded-full bg-primary/15 text-primary flex items-center justify-center shrink-0",
                                            LockIcon { class: "w-4 h-4".to_string() }
                                        }
                                        div { class: "space-y-0.5",
                                            p { class: "text-sm font-semibold text-foreground",
                                                "Sign in to publish, bookmark, upload, or message"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Your shared items stay preserved while you sign in."
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer shrink-0",
                                        onclick: move |_| {
                                            let mut slot = guard_for_open.borrow_mut();
                                            if slot.is_none() {
                                                *slot = Some(auth_store::PreserveStagedShareGuard::acquire());
                                            }
                                            show_login_modal.set(true);
                                        },
                                        "Sign In"
                                    }
                                }
                            } else if !has_signer {
                                div { class: "rounded-2xl border border-amber-500/30 bg-amber-500/10 p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3 text-xs",
                                    div { class: "space-y-0.5",
                                        p { class: "font-semibold text-foreground", "Read-only session" }
                                        p { class: "text-muted-foreground",
                                            "Connect a signer in Settings to publish notes, upload to Blossom, save bookmarks, or send DMs."
                                        }
                                    }
                                    Link {
                                        to: Route::SettingsAccount {},
                                        class: "px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition shrink-0",
                                        "Account Settings"
                                    }
                                }
                            }

                            // Destination Cards
                            div { class: "space-y-2.5",
                                p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground px-1",
                                    "Choose where to send this"
                                }
                                div { class: "space-y-2",
                                    for (idx, dest) in dests.into_iter().enumerate() {
                                        {
                                            let is_public_read = matches!(dest, ShareDest::OpenNostrLink { .. });
                                            let dm_blocked = match &dest {
                                                ShareDest::DirectMessage { disabled_reason } => disabled_reason.clone(),
                                                _ => None,
                                            };
                                            let requires_signer = !is_public_read;
                                            let disabled = *action_busy.read()
                                                || dm_blocked.is_some()
                                                || (requires_signer && !ready_to_publish);

                                            let (icon_el, accent_cls, label, subtitle) = match &dest {
                                                ShareDest::OpenNostrLink { .. } => (
                                                    rsx! { GlobeIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-primary/12 text-primary",
                                                    "Open in nostr.blue",
                                                    "View this Nostr profile, note, or article directly".to_string(),
                                                ),
                                                ShareDest::QuoteInNote { .. } => (
                                                    rsx! { PenSquareIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-blue-500/12 text-blue-600 dark:text-blue-400",
                                                    "Quote in Note",
                                                    "Open Note Composer quoting this Nostr link".to_string(),
                                                ),
                                                ShareDest::SaveNostrBookmark { .. } => (
                                                    rsx! { BookmarkIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-amber-500/12 text-amber-600 dark:text-amber-400",
                                                    if *saved_nostr_bookmark.read() { "Saved to Bookmarks" } else { "Save to Nostr Bookmarks" },
                                                    "Add to your NIP-51 bookmark list (kind 10003)".to_string(),
                                                ),
                                                ShareDest::PhotoComposer => (
                                                    rsx! { CameraIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-pink-500/12 text-pink-600 dark:text-pink-400",
                                                    "Share Photo",
                                                    "Crop, add ALT text, Public (NIP-68) or Close Friends E2E".to_string(),
                                                ),
                                                ShareDest::StoryComposer => (
                                                    rsx! { SparklesIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-purple-500/12 text-purple-600 dark:text-purple-400",
                                                    "Create Story",
                                                    "24-hour story with text stickers (Public or Close Friends)".to_string(),
                                                ),
                                                ShareDest::VideoComposer => (
                                                    rsx! { FilmIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-rose-500/12 text-rose-600 dark:text-rose-400",
                                                    "Post Video / Vert",
                                                    "NIP-71 composer with auto cover frame & orientation detection".to_string(),
                                                ),
                                                ShareDest::NoteComposer => (
                                                    rsx! { PenSquareIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-blue-500/12 text-blue-600 dark:text-blue-400",
                                                    "New Note",
                                                    if has_files {
                                                        "Compose a kind-1 note with staged Blossom media".to_string()
                                                    } else {
                                                        "Compose a public kind-1 note".to_string()
                                                    },
                                                ),
                                                ShareDest::WebBookmarkModal { .. } => (
                                                    rsx! { LinkIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-sky-500/12 text-sky-600 dark:text-sky-400",
                                                    "Save Web Bookmark",
                                                    "Review title, tags & OpenGraph preview (NIP-B0)".to_string(),
                                                ),
                                                ShareDest::BlossomUpload => (
                                                    rsx! { FlowerIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
                                                    "Upload to Blossom",
                                                    "Open Blossom Upload Sheet with BUD-06 preflight & mirroring".to_string(),
                                                ),
                                                ShareDest::DirectMessage { disabled_reason } => (
                                                    rsx! { MailIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-indigo-500/12 text-indigo-600 dark:text-indigo-400",
                                                    "Send via Direct Message",
                                                    disabled_reason.clone().unwrap_or_else(|| {
                                                        if dm_oversized > 0 {
                                                            format!("Pick a recipient first ({dm_oversized} file(s) over 25 MB will be skipped)")
                                                        } else {
                                                            "Pick a recipient and review before sending (NIP-17 E2E)".to_string()
                                                        }
                                                    }),
                                                ),
                                                ShareDest::HighlightComposer { .. } => (
                                                    rsx! { SparklesIcon { class: "w-5 h-5".to_string() } },
                                                    "bg-amber-500/12 text-amber-600 dark:text-amber-400",
                                                    "New Highlight",
                                                    "Publish a NIP-84 quote highlight linked to this page".to_string(),
                                                ),
                                            };

                                            let quick_save_args = match &dest {
                                                ShareDest::WebBookmarkModal {
                                                    url,
                                                    title,
                                                    description,
                                                } => Some((url.clone(), title.clone(), description.clone())),
                                                _ => None,
                                            };

                                            let dest_click = dest.clone();
                                            rsx! {
                                                div {
                                                    key: "dest-{idx}",
                                                    class: "flex items-stretch gap-2",
                                                    button {
                                                        r#type: "button",
                                                        disabled,
                                                        class: "flex-1 flex items-center gap-3.5 p-3.5 rounded-2xl border border-border bg-card hover:bg-accent/60 hover:border-primary/40 text-left transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                                        onclick: move |_| execute_destination.call(dest_click.clone()),
                                                        div { class: "w-10 h-10 rounded-xl {accent_cls} flex items-center justify-center shrink-0",
                                                            {icon_el}
                                                        }
                                                        div { class: "flex-1 min-w-0",
                                                            p { class: "text-sm font-semibold text-foreground", "{label}" }
                                                            p { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
                                                        }
                                                        if *action_busy.read() {
                                                            SpinnerIcon { class: "w-4 h-4 animate-spin text-muted-foreground shrink-0".to_string() }
                                                        } else {
                                                            ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                                        }
                                                    }
                                                    if let Some(qs_args) = quick_save_args {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *action_busy.read() || !ready_to_publish,
                                                            title: "Save immediately to Web Bookmarks without opening the form",
                                                            class: "px-3.5 rounded-2xl border border-border bg-card hover:bg-primary hover:text-primary-foreground hover:border-primary text-xs font-semibold text-foreground transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed flex flex-col items-center justify-center gap-1 shrink-0",
                                                            onclick: move |_| handle_quick_save_web_bookmark.call(qs_args.clone()),
                                                            if *quick_saved_bookmark.read() {
                                                                CheckCircleIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                                                                span { "Saved" }
                                                            } else {
                                                                UploadIcon { class: "w-4 h-4".to_string() }
                                                                span { "Quick Save" }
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
                } else {
                    // Empty / expired share state
                    div { class: "py-16 text-center space-y-4 max-w-md mx-auto",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-muted-foreground flex items-center justify-center",
                            AlertTriangleIcon { class: "w-7 h-7".to_string() }
                        }
                        h2 { class: "text-lg font-bold text-foreground",
                            "Nothing to share"
                        }
                        p { class: "text-sm text-muted-foreground",
                            if let Some(ref err) = *load_error.read() {
                                "{err}"
                            } else {
                                "Share a link, text, photo, video, or file to nostr.blue from another app to see destination options here."
                            }
                        }
                        div { class: "pt-2",
                            Link {
                                to: Route::Home { list: String::new() },
                                class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-sm font-semibold transition",
                                ArrowLeftIcon { class: "w-4 h-4".to_string() }
                                span { "Go Home" }
                            }
                        }
                    }
                }
            }

            if *show_login_modal.read() {
                LoginModal {
                    on_close: move |_| {
                        show_login_modal.set(false);
                        *guard_for_close.borrow_mut() = None;
                    },
                }
            }
        }
    }
}

fn should_reuse_pending_share(
    existing_batch_id: &str,
    id_trimmed: Option<&str>,
    has_fresh_query: bool,
) -> bool {
    match id_trimmed {
        Some(share_id) => existing_batch_id == share_id,
        None => !has_fresh_query,
    }
}

#[cfg(test)]
mod share_intake_tests {
    use super::should_reuse_pending_share;

    #[test]
    fn fresh_query_or_new_id_supersedes_stale_pending_share() {
        // Bare navigation (e.g. Android JNI handoff) reuses pending share.
        assert!(should_reuse_pending_share("batch-old", None, false));
        // Matching explicit `?id=` reuses already-hydrated batch.
        assert!(should_reuse_pending_share("batch-1", Some("batch-1"), false));
        assert!(should_reuse_pending_share("batch-1", Some("batch-1"), true));
        // Fresh GET query params (`?url=...` / `?text=...`) must NOT be shadowed.
        assert!(!should_reuse_pending_share("batch-old", None, true));
        // Different `?id=` must supersede stale batch.
        assert!(!should_reuse_pending_share("batch-old", Some("batch-new"), false));
    }
}
