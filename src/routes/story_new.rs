//! Story Composer (Public NIP-40 24h Story + E2E-encrypted Close Friends Story).
//!
//! Features:
//! - Public ↔ Close Friends emerald audience switcher (in Close Friends mode,
//!   media stays local until Share, then EXIF is stripped & AES-256-GCM encrypted
//!   before ephemeral Blossom upload — plaintext never touches Blossom!)
//! - Draggable text stickers (`story-text`, tappable `#hashtags`), fonts, palette,
//!   pill backgrounds, size, rotation
//! - NIP-36 Content Warning toggle + optional reason
//! - Optional `alt` accessibility description

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};

use crate::components::icons::{
    CameraIcon, EditIcon, EyeOffIcon, GlobeIcon, LockIcon, PlusIcon, StarFilledIcon, TrashIcon,
    UploadIcon, VideoIcon,
};
use crate::components::photo_crop_modal::{
    is_croppable_image_mime, CropPreset, CroppedImage, PhotoCropModal,
};
use crate::components::stories::media_measure;
use crate::components::stories::text_overlay::{StoryStageFrame, StoryTextSticker};
use crate::components::toast::show_queued_toast;
use crate::components::{
    CloseFriendsModal, ComposerCard, ComposerField, ComposerShell, ComposerWidth, MediaUploader,
};
use crate::hooks::{
    calculate_multi_hash, use_file_picker, use_unsaved_changes, FileSpec, PickedFile,
};
use crate::routes::Route;
use crate::stores::close_friends_store::delivery::{
    publish_close_friends_story, CloseFriendsMediaPayload, DeliveryPhase, DeliveryProgress,
    PublishCloseFriendsStoryParams,
};
use crate::stores::close_friends_store::list::ensure_close_friends_loaded;
use crate::stores::close_friends_store::CLOSE_FRIENDS_MEMBERS;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::{nostr_client, stories_store};
use crate::utils::stories as wire;

const STAGE_BOX_ID: &str = "story-stage-box";
const PREVIEW_MEDIA_ID: &str = "story-preview-media";

fn measure_preview(mut aspect: Signal<Option<f64>>, mut media_size: Signal<Option<(u32, u32)>>) {
    spawn(async move {
        if let Some((w, h)) = media_measure::measure_media(PREVIEW_MEDIA_ID).await {
            media_size.set(Some((w, h)));
            aspect.set(Some(f64::from(w) / f64::from(h)));
        }
    });
}

const PALETTE: [u32; 10] = [
    0xFFFFFF, 0x000000, 0xFF3B30, 0xFF9500, 0xFFCC00, 0x34C759, 0x00C7BE, 0x007AFF, 0xAF52DE,
    0xFF2D92,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickMode {
    Choose,
    Photo,
    Video,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoryAudience {
    Public,
    CloseFriends,
}

/// Maximum raw byte size allowed for an inline base64 `data:` preview fallback
/// when `platform::download::create_object_url` is unavailable (native targets).
/// Larger images and all videos skip base64 DOM injection so huge 100+ MiB
/// shared files never bloat DOM attributes or exhaust WebView memory.
const MAX_INLINE_DATA_URI_BYTES: usize = 4 * 1024 * 1024;

fn local_preview_uri(bytes: &[u8], mime: &str) -> (String, bool) {
    if let Some(obj) = crate::platform::download::create_object_url(bytes, mime) {
        return (obj, true);
    }
    if !mime.to_ascii_lowercase().starts_with("image/") || bytes.len() > MAX_INLINE_DATA_URI_BYTES {
        return (String::new(), false);
    }
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    (
        format!("data:{mime};base64,{}", BASE64_STD.encode(bytes)),
        false,
    )
}

#[component]
pub fn StoryNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let picker = use_file_picker();

    let mut audience = use_signal(|| StoryAudience::Public);
    let mut mode = use_signal(|| PickMode::Choose);
    let mut media_url = use_signal(String::new);
    let mut local_media = use_signal(|| Option::<(PickedFile, bool)>::None);
    let mut is_video = use_signal(|| false);
    let mut caption = use_signal(String::new);
    let mut alt_text = use_signal(String::new);
    let mut cw_enabled = use_signal(|| false);
    let mut cw_reason = use_signal(String::new);
    let mut overlays = use_signal(Vec::<wire::StoryText>::new);
    let mut editing = use_signal(|| None::<usize>);
    let mut drag = use_signal(|| None::<(usize, f64, f64, f64, f64)>);
    let mut stage_size = use_signal(|| None::<(f64, f64)>);
    let mut aspect = use_signal(|| None::<f64>);
    let mut media_size = use_signal(|| None::<(u32, u32)>);
    let mut publishing = use_signal(|| false);
    let mut delivery_progress = use_signal(|| Option::<DeliveryProgress>::None);
    let mut error_message = use_signal(|| None::<String>);
    let mut show_cf_modal = use_signal(|| false);
    let mut show_crop_modal = use_signal(|| false);

    let has_signer = *nostr_client::HAS_SIGNER.read();
    use_effect(use_reactive!(|has_signer| {
        if has_signer {
            spawn(async {
                let _ = ensure_close_friends_loaded().await;
            });
        }
    }));

    use_drop(move || {
        if let Some((_, true)) = local_media.peek().as_ref() {
            crate::platform::download::revoke_object_url(Some(&media_url.peek()));
        }
    });

    let content_hash = use_memo(move || {
        let overlays_repr = format!("{:?}", overlays.read().as_slice());
        calculate_multi_hash(&[
            &media_url.read(),
            if local_media.read().is_some() { "local" } else { "" },
            if *is_video.read() { "video" } else { "photo" },
            &caption.read(),
            &alt_text.read(),
            &overlays_repr,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let url_for_measure = media_url.read().clone();
    use_effect(use_reactive(&url_for_measure, move |url: String| {
        if url.is_empty() {
            aspect.set(None);
            stage_size.set(None);
            media_size.set(None);
            return;
        }
        measure_preview(aspect, media_size);
        measure_stage(stage_size);
    }));

    let is_cf = *audience.read() == StoryAudience::CloseFriends;
    let cf_count = CLOSE_FRIENDS_MEMBERS.read().len();
    let has_local_bytes = local_media.read().is_some();
    let has_media = !media_url.read().is_empty() || has_local_bytes;
    let selected = (*editing.read()).filter(|&i| i < overlays.read().len());
    let can_publish = has_media
        && !*publishing.read()
        && has_signer
        && (!is_cf || (cf_count > 0 && has_local_bytes));

    let caption_value = caption.read().clone();
    let mode_now = *mode.read();
    let video_mode = mode_now == PickMode::Video;
    let accept = if video_mode { "video/*" } else { "image/*" };
    let local_spec = FileSpec {
        accept,
        max_bytes: if video_mode {
            24 * 1024 * 1024 // keep encrypted video comfortably under 25 MiB decrypt cap
        } else {
            15 * 1024 * 1024
        },
    };
    let preview_src = media_url.read().clone();
    let stickers: Vec<(usize, String, wire::StoryText)> = overlays
        .read()
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                i,
                format!(
                    "left:{:.4}%; top:{:.4}%; transform:translate(-50%,-50%) rotate({:.4}rad);",
                    s.x * 100.0,
                    s.y * 100.0,
                    s.rotation
                ),
                s.clone(),
            )
        })
        .collect();

    let on_local_picked = use_callback(move |res: Result<PickedFile, String>| match res {
        Ok(file) => {
            if let Some((_, true)) = local_media.peek().as_ref() {
                crate::platform::download::revoke_object_url(Some(&media_url.peek()));
            }
            let (uri, is_obj) = local_preview_uri(&file.bytes, &file.mime_type);
            let vid = file.mime_type.to_ascii_lowercase().starts_with("video/");
            is_video.set(video_mode || vid);
            local_media.set(Some((file, is_obj)));
            media_url.set(uri);
            overlays.set(Vec::new());
            editing.set(None);
        }
        Err(e) => toast.error(e, ToastOptions::new()),
    });

    // Consume one-shot incoming OS share seed into local staging so the user
    // gets an instant 9:16 canvas preview without uploading before confirmation.
    use_effect(move || {
        if let Some((seed_caption, seed_file)) =
            crate::stores::ui::incoming_share::take_story_seed()
        {
            if let Some(c) = seed_caption {
                let caption_empty = caption.peek().trim().is_empty();
                if caption_empty {
                    caption.set(c);
                }
            }
            let vid = seed_file.mime_type.to_ascii_lowercase().starts_with("video/");
            mode.set(if vid { PickMode::Video } else { PickMode::Photo });
            on_local_picked.call(Ok(seed_file));
        }
    });

    let do_publish = move |_| {
        if !can_publish {
            return;
        }
        publishing.set(true);
        error_message.set(None);
        delivery_progress.set(None);

        let caption_val = caption.read().clone();
        let alt_val = alt_text.read().trim().to_string();
        let cw_opt = if *cw_enabled.read() {
            Some(cw_reason.read().trim().to_string())
        } else {
            None
        };
        let url = media_url.read().clone();
        let vid = *is_video.read();
        let overlays_val = overlays.read().clone();
        let dim = *media_size.read();
        let cf_mode = *audience.peek() == StoryAudience::CloseFriends;
        let local_snap = local_media.peek().clone();
        let toast_api = toast;

        spawn(async move {
            if cf_mode {
                let Some((picked, _)) = local_snap else {
                    error_message.set(Some("Select a local photo or video for Close Friends".to_string()));
                    publishing.set(false);
                    return;
                };
                let mut texts: Vec<&str> = vec![caption_val.as_str()];
                texts.extend(overlays_val.iter().map(|o| o.text.as_str()));
                let extracted_tags = wire::extract_hashtags(&texts);
                let params = PublishCloseFriendsStoryParams {
                    caption: caption_val,
                    media: CloseFriendsMediaPayload {
                        bytes: picked.bytes,
                        mime_type: picked.mime_type,
                        alt: (!alt_val.is_empty()).then_some(alt_val),
                        preview_bytes: None,
                        dim_hint: dim,
                    },
                    is_video: vid,
                    overlays: overlays_val,
                    hashtags: extracted_tags,
                    content_warning: cw_opt,
                };
                match publish_close_friends_story(params, |prog| {
                    delivery_progress.set(Some(prog));
                })
                .await
                {
                    Ok(report) => {
                        toast_api.success(
                            format!("Encrypted story sent to {} Close Friends", report.delivered),
                            ToastOptions::new(),
                        );
                        unsaved.mark_saved(*content_hash.peek());
                        navigator.push(Route::Photos {});
                    }
                    Err(e) => {
                        error_message.set(Some(e));
                        publishing.set(false);
                    }
                }
            } else {
                // If the story came from local staged bytes (e.g. OS share intent),
                // upload to Blossom on Share confirmation rather than silently on mount.
                let final_url = if let Some((picked, _)) = local_snap {
                    let is_img = picked.mime_type.to_ascii_lowercase().starts_with("image/");
                    let upload_res = if is_img {
                        crate::stores::media::blossom_store::upload_image_with_meta(
                            picked.bytes,
                            picked.mime_type,
                            88,
                            None,
                        )
                        .await
                    } else {
                        crate::stores::media::blossom_store::upload_file_with_meta(
                            picked.bytes,
                            picked.mime_type,
                            None,
                        )
                        .await
                    };
                    match upload_res {
                        Ok(meta) => {
                            let uploaded_url = meta.url.clone();
                            crate::stores::media::imeta::register_attachment(meta.into());
                            uploaded_url
                        }
                        Err(e) => {
                            error_message.set(Some(format!("Upload failed: {e}")));
                            publishing.set(false);
                            return;
                        }
                    }
                } else {
                    url
                };

                match nostr_client::publish_story_with_options(
                    caption_val,
                    final_url,
                    vid,
                    dim,
                    overlays_val,
                    cw_opt,
                    (!alt_val.is_empty()).then_some(alt_val),
                )
                .await
                {
                    Ok(result) => {
                        show_queued_toast(toast_api, "Story");
                        unsaved.mark_saved(*content_hash.peek());
                        if let Some(event) = &result.event {
                            stories_store::add_published(event);
                        }
                        navigator.push(Route::Photos {});
                    }
                    Err(e) => {
                        log::error!("Failed to publish story: {e}");
                        error_message.set(Some(e));
                        publishing.set(false);
                    }
                }
            }
        });
    };

    let input_id = picker.input_id();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Story),
            title: "Create Story".to_string(),
            subtitle: Some(if is_cf {
                format!("Close Friends · Encrypted 24h story · {cf_count} people")
            } else {
                "Expires in 24 hours · NIP-40 · Stickers stay tappable".to_string()
            }),
            width: ComposerWidth::Standard,
            back_route: Some(Route::Photos {}),
            submit_label: if is_cf {
                "Share to Close Friends".to_string()
            } else {
                "Share Story".to_string()
            },
            submitting_label: if is_cf {
                "Encrypting & sharing…".to_string()
            } else {
                "Sharing…".to_string()
            },
            can_submit: can_publish,
            is_submitting: *publishing.read(),
            on_submit: do_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),

            // Hidden input for local Close Friends media picking on Web
            input {
                id: "{input_id}",
                r#type: "file",
                accept: "{accept}",
                class: "hidden",
                onchange: move |_| {
                    picker.take_input(local_spec, move |res| {
                        on_local_picked.call(res);
                    });
                },
            }

            // Audience Switcher
            div { class: "flex flex-wrap items-center justify-between gap-2 p-2.5 rounded-2xl bg-card border border-border/70",
                div { class: "inline-flex items-center p-1 rounded-full bg-muted/70 gap-1",
                    button {
                        r#type: "button",
                        disabled: *publishing.read(),
                        class: if !is_cf {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| {
                            audience.set(StoryAudience::Public);
                        },
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        "Public"
                    }
                    button {
                        r#type: "button",
                        disabled: *publishing.read(),
                        class: if is_cf {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-emerald-600 text-white shadow-2xs transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-emerald-600 dark:hover:text-emerald-400 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            if !is_cf && !media_url.peek().is_empty() && local_media.peek().is_none() {
                                // Clear already-public Blossom URL so Close Friends always encrypts local bytes
                                media_url.set(String::new());
                                mode.set(PickMode::Choose);
                            }
                            audience.set(StoryAudience::CloseFriends);
                        },
                        StarFilledIcon { class: "w-3.5 h-3.5".to_string() }
                        "Close Friends"
                        if cf_count > 0 {
                            span { class: "px-1.5 py-0.2 rounded-full bg-black/15 text-[10px] tabular-nums",
                                "{cf_count}"
                            }
                        }
                    }
                }
                if is_cf {
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-emerald-700 dark:text-emerald-300 hover:underline cursor-pointer px-2",
                        onclick: move |_| show_cf_modal.set(true),
                        if cf_count == 0 {
                            "Add Close Friends →"
                        } else {
                            "Manage ({cf_count})"
                        }
                    }
                }
            }

            if let Some(prog) = delivery_progress.read().as_ref()
                && *publishing.read()
            {
                div { class: "p-3.5 rounded-2xl bg-emerald-500/10 border border-emerald-500/25 space-y-1.5",
                    div { class: "flex items-center justify-between text-xs font-medium text-emerald-700 dark:text-emerald-300",
                        span { class: "inline-flex items-center gap-1.5",
                            LockIcon { class: "w-3.5 h-3.5".to_string() }
                            match prog.phase {
                                DeliveryPhase::StrippingAndEncrypting => "Encrypting story...",
                                DeliveryPhase::UploadingBlobs => "Uploading encrypted blob...",
                                DeliveryPhase::WrappingAndSending => "Delivering to Close Friends...",
                                DeliveryPhase::Done => "Sent!",
                            }
                        }
                        span { class: "tabular-nums", "{prog.done} / {prog.total}" }
                    }
                }
            }

            if !has_media {
                if mode_now == PickMode::Choose {
                    ComposerCard {
                        div { class: "py-8 sm:py-12 text-center space-y-6",
                            div { class: "space-y-1.5",
                                h2 { class: "text-lg font-bold text-foreground",
                                    if is_cf {
                                        "Share a private 24-hour Close Friends story"
                                    } else {
                                        "Share a moment that lasts 24 hours"
                                    }
                                }
                                p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                                    if is_cf {
                                        "Your photo or video is encrypted on your device before upload and visible only to your Close Friends circle."
                                    } else {
                                        "Choose a photo or short video, then layer draggable text stickers and #hashtags directly over the canvas."
                                    }
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3.5 max-w-md mx-auto",
                                button {
                                    r#type: "button",
                                    class: "group p-5 rounded-2xl border border-border bg-background hover:border-pink-500/50 hover:bg-pink-500/5 transition flex flex-col items-center gap-3 cursor-pointer",
                                    onclick: move |_| mode.set(PickMode::Photo),
                                    span { class: "w-14 h-14 rounded-full nb-orb-surface text-pink-500 flex items-center justify-center group-hover:scale-105 transition-transform",
                                        CameraIcon { class: "w-7 h-7".to_string() }
                                    }
                                    div {
                                        div { class: "font-semibold text-foreground text-sm", "Photo Story" }
                                        div { class: "text-xs text-muted-foreground mt-0.5",
                                            if is_cf { "Kind 20 · Encrypted" } else { "Kind 20 · Blossom upload" }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "group p-5 rounded-2xl border border-border bg-background hover:border-purple-500/50 hover:bg-purple-500/5 transition flex flex-col items-center gap-3 cursor-pointer",
                                    onclick: move |_| mode.set(PickMode::Video),
                                    span { class: "w-14 h-14 rounded-full nb-orb-surface text-purple-500 flex items-center justify-center group-hover:scale-105 transition-transform",
                                        VideoIcon { class: "w-7 h-7".to_string() }
                                    }
                                    div {
                                        div { class: "font-semibold text-foreground text-sm", "Video Story" }
                                        div { class: "text-xs text-muted-foreground mt-0.5",
                                            if is_cf { "Kind 22 · Encrypted (up to 24 MB)" } else { "Kind 22 · Up to 100 MB" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if is_cf {
                    // Close Friends mode: stage file locally without uploading plaintext!
                    ComposerCard {
                        title: Some(if video_mode { "Select Private Video".to_string() } else { "Select Private Photo".to_string() }),
                        header_right: Some(rsx! {
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                onclick: move |_| mode.set(PickMode::Choose),
                                "Switch type"
                            }
                        }),
                        div { class: "py-8 text-center space-y-3",
                            p { class: "text-xs text-muted-foreground",
                                "The file stays strictly on your device until you tap Share to Close Friends."
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full bg-emerald-600 text-white text-sm font-semibold hover:bg-emerald-700 transition cursor-pointer",
                                onclick: move |_| {
                                    picker.pick(local_spec, move |res| {
                                        on_local_picked.call(res);
                                    });
                                },
                                UploadIcon { class: "w-4 h-4".to_string() }
                                if video_mode { "Choose Video" } else { "Choose Photo" }
                            }
                        }
                    }
                } else {
                    ComposerCard {
                        title: Some(if video_mode { "Upload Video Story".to_string() } else { "Upload Photo Story".to_string() }),
                        header_right: Some(rsx! {
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-blue-500 hover:underline cursor-pointer",
                                onclick: move |_| mode.set(PickMode::Choose),
                                "Switch type"
                            }
                        }),
                        MediaUploader {
                            accept,
                            crop_preset: (!video_mode).then_some(CropPreset::Portrait),
                            button_label: if video_mode { "Upload Video".to_string() } else { "Upload Photo".to_string() },
                            max_bytes: if video_mode { 100 * 1024 * 1024 } else { 10 * 1024 * 1024 },
                            on_upload: move |url: String| {
                                is_video.set(video_mode);
                                media_url.set(url);
                                overlays.set(Vec::new());
                                editing.set(None);
                            },
                        }
                    }
                }
            } else {
                div { class: "grid grid-cols-1 lg:grid-cols-[minmax(0,380px)_minmax(0,1fr)] gap-5 items-start",
                    // Left: WYSIWYG 9:16 story canvas
                    div { class: "space-y-2.5",
                        div {
                            class: "relative w-full max-w-[380px] mx-auto aspect-9/16 bg-black rounded-2xl overflow-hidden border border-border shadow-lg",
                            div {
                                class: "absolute inset-0 flex items-center justify-center",
                                style: "container-type: size;",
                                StoryStageFrame {
                                    aspect: *aspect.read(),
                                    div {
                                        id: "{STAGE_BOX_ID}",
                                        class: "relative w-full h-full touch-none",
                                        onpointermove: move |evt: Event<PointerData>| {
                                            let Some((i, start_x, start_y, orig_x, orig_y)) = *drag.read() else {
                                                return;
                                            };
                                            let Some((w, h)) = *stage_size.read() else { return; };
                                            if w <= 0.0 || h <= 0.0 {
                                                return;
                                            }
                                            let coords = evt.data().client_coordinates();
                                            let dx = (coords.x - start_x) / w;
                                            let dy = (coords.y - start_y) / h;
                                            if let Some(sticker) = overlays.write().get_mut(i) {
                                                sticker.x = (orig_x + dx).clamp(0.0, 1.0);
                                                sticker.y = (orig_y + dy).clamp(0.0, 1.0);
                                            }
                                        },
                                        onpointerup: move |_| drag.set(None),
                                        onpointerleave: move |_| drag.set(None),
                                        onpointercancel: move |_| drag.set(None),
                                        if preview_src.is_empty() {
                                            {
                                                let local_meta = local_media.read().as_ref().map(|(f, _)| {
                                                    (f.name.clone(), crate::utils::format::format_bytes(f.bytes.len()))
                                                });
                                                let (fname, fsize) = local_meta.unwrap_or_else(|| {
                                                    ("Staged media".to_string(), String::new())
                                                });
                                                rsx! {
                                                    div { class: "w-full h-full flex flex-col items-center justify-center gap-2 p-6 text-center text-white/85",
                                                        if *is_video.read() {
                                                            VideoIcon { class: "w-10 h-10 text-purple-400".to_string() }
                                                        } else {
                                                            CameraIcon { class: "w-10 h-10 text-pink-400".to_string() }
                                                        }
                                                        p { class: "text-sm font-semibold truncate max-w-full", "{fname}" }
                                                        if !fsize.is_empty() {
                                                            p { class: "text-xs text-white/60", "{fsize} · Ready to share" }
                                                        }
                                                    }
                                                }
                                            }
                                        } else if *is_video.read() {
                                            video {
                                                id: "{PREVIEW_MEDIA_ID}",
                                                class: "w-full h-full object-contain",
                                                src: "{preview_src}",
                                                controls: true,
                                                "playsinline": "true",
                                                onloadedmetadata: move |_evt| {
                                                    measure_preview(aspect, media_size);
                                                },
                                            }
                                        } else {
                                            img {
                                                id: "{PREVIEW_MEDIA_ID}",
                                                class: "w-full h-full object-contain",
                                                src: "{preview_src}",
                                                alt: "Story preview",
                                                onload: move |_| {
                                                    measure_preview(aspect, media_size);
                                                },
                                            }
                                        }
                                        for (i, placement, sticker) in stickers.into_iter() {
                                            div {
                                                key: "{i}",
                                                class: "absolute cursor-grab active:cursor-grabbing touch-none",
                                                style: "{placement}",
                                                onpointerdown: {
                                                    let mut drag = drag;
                                                    move |evt: Event<PointerData>| {
                                                        evt.stop_propagation();
                                                        let coords = evt.data().client_coordinates();
                                                        let sticker =
                                                            overlays.read().get(i).cloned();
                                                        if let Some(sticker) = sticker {
                                                            drag.set(Some((
                                                                i,
                                                                coords.x,
                                                                coords.y,
                                                                sticker.x,
                                                                sticker.y,
                                                            )));
                                                        }
                                                        editing.set(Some(i));
                                                        measure_stage(stage_size);
                                                    }
                                                },
                                                div {
                                                    class: if selected == Some(i) {
                                                        "ring-2 ring-blue-400/90 ring-offset-0 rounded-md"
                                                    } else {
                                                        ""
                                                    },
                                                    StoryTextSticker {
                                                        text: sticker.clone(),
                                                        positioned: false,
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "absolute bottom-3 right-3 inline-flex items-center gap-1.5 px-3.5 py-2 rounded-full bg-black/70 text-white text-xs font-semibold hover:bg-black/85 transition backdrop-blur-md cursor-pointer",
                                onclick: move |_| {
                                    if overlays.read().len() >= wire::STORY_TEXT_MAX_COUNT {
                                        return;
                                    }
                                    let n = overlays.read().len();
                                    overlays.write().push(wire::StoryText {
                                        text: String::new(),
                                        y: 0.3 + 0.1 * ((n % 5) as f64),
                                        ..Default::default()
                                    });
                                    editing.set(Some(n));
                                },
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                "Text Sticker"
                            }
                        }
                        div { class: "flex items-center justify-center gap-4",
                            if !*is_video.read()
                                && local_media
                                    .read()
                                    .as_ref()
                                    .is_some_and(|(f, _)| is_croppable_image_mime(&f.mime_type))
                            {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 text-xs font-medium text-foreground hover:text-primary transition cursor-pointer",
                                    onclick: move |_| show_crop_modal.set(true),
                                    EditIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Crop (9:16)"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-muted-foreground hover:text-destructive transition cursor-pointer",
                                onclick: move |_| {
                                    show_crop_modal.set(false);
                                    if let Some((_, true)) = local_media.write().take() {
                                        crate::platform::download::revoke_object_url(Some(&media_url.peek()));
                                    }
                                    media_url.set(String::new());
                                    overlays.set(Vec::new());
                                    editing.set(None);
                                    mode.set(PickMode::Choose);
                                },
                                "Replace media"
                            }
                        }
                    }

                    // Right: Sticker controls + caption + alt + CW
                    div { class: "space-y-4",
                        if let Some(i) = selected {
                            StickerTools {
                                index: i,
                                overlays,
                                on_remove: move |i: usize| {
                                    overlays.write().remove(i);
                                    editing.set(None);
                                },
                            }
                        } else {
                            ComposerCard {
                                title: Some("Text Stickers".to_string()),
                                description: Some("Tap \"+ Text Sticker\" on the preview to add draggable text overlays. Drag stickers directly on the canvas to position them.".to_string()),
                                div {}
                            }
                        }

                        ComposerCard {
                            title: Some("Caption & Options".to_string()),
                            ComposerField {
                                label: "Story caption".to_string(),
                                counter: Some(format!("{}/2200", caption_value.chars().count())),
                                helper: Some("Optional caption attached alongside your 24-hour story.".to_string()),
                                textarea {
                                    class: "w-full px-3.5 py-2.5 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring resize-none transition",
                                    rows: 3,
                                    maxlength: "2200",
                                    placeholder: "Say something…",
                                    value: "{caption_value}",
                                    oninput: move |e| caption.set(e.value()),
                                }
                            }
                            ComposerField {
                                label: "ALT description (optional)".to_string(),
                                input {
                                    r#type: "text",
                                    class: "w-full px-3.5 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring transition",
                                    placeholder: "Describe this story for screen readers",
                                    value: "{alt_text}",
                                    oninput: move |e| alt_text.set(e.value()),
                                }
                            }
                            // NIP-36 Content Warning toggle
                            div { class: "pt-1 space-y-2",
                                label { class: "flex items-center gap-2 text-sm cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        checked: *cw_enabled.read(),
                                        class: "rounded accent-primary",
                                        onchange: move |e| cw_enabled.set(e.checked()),
                                    }
                                    EyeOffIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    span { class: "font-medium", "Content warning (NIP-36)" }
                                }
                                if *cw_enabled.read() {
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3.5 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring transition",
                                        placeholder: "Reason (optional, e.g. flashing lights, spoiler)",
                                        value: "{cw_reason}",
                                        oninput: move |e| cw_reason.set(e.value()),
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if *show_crop_modal.read()
                && let Some((picked_file, _)) = local_media.read().clone()
            {
                PhotoCropModal {
                    bytes: picked_file.bytes,
                    mime_type: picked_file.mime_type,
                    initial_preset: Some(CropPreset::Portrait),
                    on_apply: move |cropped: CroppedImage| {
                        let old_is_obj = matches!(local_media.peek().as_ref(), Some((_, true)));
                        let old_url = media_url.peek().clone();
                        let (new_uri, is_obj) =
                            local_preview_uri(&cropped.bytes, &cropped.mime_type);
                        if let Some((slot, slot_is_obj)) = local_media.write().as_mut() {
                            slot.bytes = cropped.bytes;
                            slot.mime_type = cropped.mime_type;
                            *slot_is_obj = is_obj;
                        }
                        if old_is_obj {
                            crate::platform::download::revoke_object_url(Some(&old_url));
                        }
                        media_url.set(new_uri);
                        if let Some((w, h)) = cropped.dim
                            && w > 0
                            && h > 0
                        {
                            media_size.set(Some((w, h)));
                            aspect.set(Some(f64::from(w) / f64::from(h)));
                        }
                        show_crop_modal.set(false);
                    },
                    on_cancel: move |_| show_crop_modal.set(false),
                }
            }

            CloseFriendsModal { show: show_cf_modal }
        }
    }
}

fn measure_stage(mut stage_size: Signal<Option<(f64, f64)>>) {
    spawn(async move {
        let script = format!(
            "const el=document.getElementById({id});\
             if(el){{const r=el.getBoundingClientRect();return [r.width,r.height];}}\
             return null;",
            id = serde_json::to_string(STAGE_BOX_ID).unwrap_or_default(),
        );
        if let Ok(value) = document::eval(&script).await
            && let Some(dims) = value.as_array()
        {
            let w = dims.first().and_then(|v| v.as_f64());
            let h = dims.get(1).and_then(|v| v.as_f64());
            if let (Some(w), Some(h)) = (w, h) {
                stage_size.set(Some((w, h)));
            }
        }
    });
}

fn update_sticker(
    mut overlays: Signal<Vec<wire::StoryText>>,
    index: usize,
    change: impl FnOnce(&mut wire::StoryText),
) {
    if let Some(sticker) = overlays.write().get_mut(index) {
        change(sticker);
    }
}

#[component]
fn StickerTools(
    index: usize,
    mut overlays: Signal<Vec<wire::StoryText>>,
    on_remove: EventHandler<usize>,
) -> Element {
    let sticker = overlays.read().get(index).cloned().unwrap_or_default();
    let max_chars = wire::STORY_TEXT_MAX_CHARS;
    let min_scale = wire::STORY_TEXT_MIN_SCALE;
    let max_scale = wire::STORY_TEXT_MAX_SCALE;
    let swatches: Vec<(u32, String)> = PALETTE
        .iter()
        .map(|&c| {
            let border = if sticker.color == c {
                "#3b82f6"
            } else {
                "transparent"
            };
            (c, format!("background:#{c:06x}; border-color:{border};"))
        })
        .collect();
    let font_names = [
        (wire::StoryTextFont::Classic, "Classic"),
        (wire::StoryTextFont::Bold, "Bold"),
        (wire::StoryTextFont::Serif, "Serif"),
        (wire::StoryTextFont::Mono, "Mono"),
        (wire::StoryTextFont::Italic, "Italic"),
    ];
    rsx! {
        ComposerCard {
            title: Some("Edit Sticker".to_string()),
            header_right: Some(rsx! {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium text-destructive hover:bg-destructive/10 transition cursor-pointer",
                    aria_label: "Remove text sticker",
                    onclick: move |_| on_remove.call(index),
                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                    "Remove"
                }
            }),
            input {
                class: "w-full px-3.5 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                r#type: "text",
                maxlength: "{max_chars}",
                placeholder: "Write on your story… #hashtags stay tappable",
                value: "{sticker.text}",
                oninput: move |e| {
                    let value = e.value();
                    update_sticker(overlays, index, move |s| s.text = value);
                },
            }
            div { class: "flex flex-wrap gap-1.5",
                for (font, name) in font_names {
                    button {
                        key: "{name}",
                        r#type: "button",
                        class: if sticker.font == font {
                            "px-3 py-1 rounded-full bg-blue-500 text-white text-xs font-semibold transition cursor-pointer"
                        } else {
                            "px-3 py-1 rounded-full border border-border text-xs font-medium text-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| update_sticker(overlays, index, move |s| s.font = font),
                        "{name}"
                    }
                }
            }
            div { class: "flex flex-wrap gap-2 items-center",
                for (color, swatch_style) in swatches.iter() {
                    button {
                        key: "{color}",
                        r#type: "button",
                        class: "w-7 h-7 rounded-full border-2 shadow-xs transition cursor-pointer",
                        style: "{swatch_style}",
                        aria_label: "Text colour",
                        onclick: {
                            let color = *color;
                            move |_| {
                                update_sticker(overlays, index, move |s| s.color = color);
                            }
                        },
                    }
                }
            }
            div { class: "flex flex-wrap items-center gap-2",
                button {
                    r#type: "button",
                    class: "px-3 py-1.5 rounded-full border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                    onclick: move |_| {
                        update_sticker(overlays, index, move |s| {
                            s.background = match s.background {
                                wire::StoryTextBackground::None => wire::StoryTextBackground::Solid,
                                wire::StoryTextBackground::Solid => wire::StoryTextBackground::Veil,
                                wire::StoryTextBackground::Veil => wire::StoryTextBackground::None,
                            }
                        });
                    },
                    "Pill: {sticker.background.as_str()}"
                }
                button {
                    r#type: "button",
                    class: "px-2.5 py-1.5 rounded-full border border-border text-xs hover:bg-accent transition cursor-pointer",
                    aria_label: "Rotate left",
                    onclick: move |_| {
                        update_sticker(overlays, index, move |s| s.rotation -= std::f64::consts::PI / 12.0);
                    },
                    "↺"
                }
                button {
                    r#type: "button",
                    class: "px-2.5 py-1.5 rounded-full border border-border text-xs hover:bg-accent transition cursor-pointer",
                    aria_label: "Rotate right",
                    onclick: move |_| {
                        update_sticker(overlays, index, move |s| s.rotation += std::f64::consts::PI / 12.0);
                    },
                    "↻"
                }
                input {
                    class: "flex-1 min-w-[120px] accent-blue-500",
                    r#type: "range",
                    min: "{min_scale}",
                    max: "{max_scale}",
                    step: "0.05",
                    value: "{sticker.scale}",
                    aria_label: "Text size",
                    oninput: move |e| {
                        let Ok(v) = e.value().parse::<f64>() else { return };
                        update_sticker(overlays, index, move |s| {
                            s.scale = v.clamp(
                                wire::STORY_TEXT_MIN_SCALE,
                                wire::STORY_TEXT_MAX_SCALE,
                            );
                        });
                    },
                }
            }
        }
    }
}
