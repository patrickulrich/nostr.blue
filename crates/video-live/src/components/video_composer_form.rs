//! Unified NIP-71 Video & Vert Composer (`VideoNewPortrait` + `VideoNewLandscape`).
//!
//! Modernized on `ComposerShell` + Blossom uploads with:
//! - Automatic client-side metadata extraction (`dim`, `duration`, `blurhash`, `thumbhash`)
//! - Automatic cover poster frame capture & Blossom upload + interactive
//!   "Use current video frame" picker
//! - Stateful orientation-kind mismatch guard (`34235` Landscape vs `34236` Portrait)
//!   allowing 1-click kind switching without losing form inputs
//! - NIP-92 `imeta` alt-text, `MentionAutocomplete` description, `ComposerTagChips`,
//!   and `NostrPublishOptionsBar` with live `imeta` / `duration` / `published_at` previews

use crate::components::icons::{
    AlertTriangleIcon, CameraIcon, ClockIcon, FilmIcon, PlusIcon, SparklesIcon, SpinnerIcon,
    TrashIcon, VideoIcon,
};
use crate::components::toast::show_queued_toast;
use crate::components::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth, MediaUploader,
    MentionAutocomplete, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar,
};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::platform::dom::extract_video_upload_metadata_script;
use crate::stores::media::{blossom_store, imeta};
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::utils::video_kinds::format_video_duration;
use base64::Engine as _;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use serde::Deserialize;

const COMPOSER_VIDEO_ID: &str = "video-composer-preview";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtractedVideoMeta {
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    poster_base64: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VideoKind {
    Video,
    Short,
}

impl VideoKind {
    fn from_portrait(portrait: bool) -> Self {
        if portrait {
            Self::Short
        } else {
            Self::Video
        }
    }

    fn is_portrait(self) -> bool {
        matches!(self, Self::Short)
    }

    fn action_icon(self) -> Element {
        match self {
            Self::Video => rsx! { VideoIcon { class: "w-4 h-4".to_string() } },
            Self::Short => rsx! { FilmIcon { class: "w-4 h-4".to_string() } },
        }
    }

    fn action_accent(self) -> &'static str {
        match self {
            Self::Video => "bg-blue-500/12 text-blue-600 dark:text-blue-400",
            Self::Short => "bg-rose-500/12 text-rose-600 dark:text-rose-400",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            Self::Video => "Upload Video",
            Self::Short => "Create Vert",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Video => "NIP-71 · Kind 34235 · Landscape video",
            Self::Short => "NIP-71 · Kind 34236 · Portrait 9:16 vert",
        }
    }

    fn event_kind(self) -> u16 {
        match self {
            Self::Video => 34235,
            Self::Short => 34236,
        }
    }

    fn back_route(self) -> NavigationTarget {
        match self {
            Self::Video => crate::route_paths::videos().into(),
            Self::Short => crate::route_paths::videos_verts().into(),
        }
    }

    fn video_label(self) -> &'static str {
        match self {
            Self::Video => "Landscape Video (16:9 recommended)",
            Self::Short => "Portrait Video (9:16 vertical recommended)",
        }
    }

    fn preview_classes(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Video => (
                "space-y-2.5",
                "w-full aspect-video bg-black rounded-xl border border-border",
                "w-full max-w-md aspect-video object-cover rounded-xl border border-border",
            ),
            Self::Short => (
                "flex flex-col items-center gap-2.5",
                "w-full max-w-[300px] aspect-[9/16] bg-black rounded-xl border border-border",
                "w-full max-w-[260px] aspect-[9/16] object-cover rounded-xl border border-border",
            ),
        }
    }

    fn placeholders(self) -> (&'static str, &'static str, Vec<String>) {
        match self {
            Self::Video => (
                "Give your video a clear title",
                "Describe your video... supports @mentions and links",
                vec![
                    "video".to_string(),
                    "nostr".to_string(),
                    "tutorial".to_string(),
                    "podcast".to_string(),
                ],
            ),
            Self::Short => (
                "Give your vert a catchy title",
                "Add a short description... supports @mentions",
                vec![
                    "verts".to_string(),
                    "nostr".to_string(),
                    "shorts".to_string(),
                    "clips".to_string(),
                ],
            ),
        }
    }
}

/// The video composer. `portrait` initializes as a Vert (kind 34236), landscape as a Video (kind 34235).
#[component]
pub fn VideoComposerForm(portrait: bool) -> Element {
    let navigator = navigator();
    let toast = consume_toast();

    let shared_seed = use_hook(nostrblue_core::stores::ui::incoming_share::take_video_seed);
    let (seed_title, seed_desc, seed_file, seed_portrait) = match shared_seed {
        Some((t, d, f, p)) => (t, d, Some(f), Some(p)),
        None => (None, None, None, None),
    };

    let mut active_kind = use_signal(move || {
        VideoKind::from_portrait(seed_portrait.unwrap_or(portrait))
    });
    use_effect(use_reactive(&portrait, move |p| {
        if seed_portrait.is_none() {
            active_kind.set(VideoKind::from_portrait(p));
        }
    }));

    let mut title = use_signal(move || seed_title.unwrap_or_default());
    let mut description = use_signal(move || seed_desc.unwrap_or_default());
    // One-shot handoff of any incoming shared video file into `MediaUploader`.
    // `MediaUploader` captures `initial_file` once in its mount `use_signal`, so
    // moving it out on initial mount avoids cloning 100+ MiB byte buffers on
    // every keystroke or form re-render.
    let pending_video_seed = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(seed_file)));
    let pending_video_seed_for_upload = pending_video_seed.clone();
    let mut video_url = use_signal(|| None::<String>);
    let mut video_alt = use_signal(String::new);
    let mut thumbnail_url = use_signal(String::new);
    let hashtags = use_signal(Vec::<String>::new);
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut show_video_uploader = use_signal(|| true);
    let mut show_thumbnail_uploader = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);

    // Client-side extracted video metadata & cover state
    let mut extracted_dim = use_signal(|| Option::<(u32, u32)>::None);
    let mut extracted_duration = use_signal(|| Option::<f64>::None);
    let mut extracted_blurhash = use_signal(|| Option::<String>::None);
    let mut extracted_thumbhash = use_signal(|| Option::<String>::None);
    let mut extracting_meta = use_signal(|| false);
    let mut capturing_frame = use_signal(|| false);
    let mut user_custom_thumbnail = use_signal(|| false);
    let mut auto_cover_generated = use_signal(|| false);
    let mut meta_extracted_for_url = use_signal(|| Option::<String>::None);
    let extract_guard = use_stale_guard();

    let kind = *active_kind.read();
    let is_portrait = kind.is_portrait();

    let content_hash = use_memo(move || {
        let video = video_url.read().clone().unwrap_or_default();
        let tags_str = hashtags.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &video,
            &video_alt.read(),
            &thumbnail_url.read(),
            &tags_str,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish = !title.read().trim().is_empty()
        && video_url.read().is_some()
        && !*is_publishing.read()
        && *HAS_SIGNER.read();

    let mut run_extract = move |vid_url: String, seek_secs: Option<f64>, force_cover: bool| {
        let tok = extract_guard.bump();
        if force_cover {
            capturing_frame.set(true);
        } else {
            extracting_meta.set(true);
        }
        spawn(async move {
            let js = extract_video_upload_metadata_script(COMPOSER_VIDEO_ID, seek_secs);
            let eval_res = document::eval(&js).await;
            if extract_guard.is_stale(tok) {
                return;
            }
            let parsed = eval_res
                .ok()
                .and_then(|val| serde_json::from_value::<ExtractedVideoMeta>(val).ok());
            let Some(meta) = parsed else {
                extracting_meta.set(false);
                capturing_frame.set(false);
                if force_cover {
                    toast.error(
                        "Could not capture frame from this video (cross-origin or not loaded yet)."
                            .to_string(),
                        ToastOptions::new(),
                    );
                }
                return;
            };

            let dim = (meta.width > 0 && meta.height > 0).then_some((meta.width, meta.height));
            let dur = meta.duration.filter(|d| d.is_finite() && *d > 0.0);
            if dim.is_some() {
                extracted_dim.set(dim);
            }
            if dur.is_some() {
                extracted_duration.set(dur);
            }
            imeta::update_video_metadata(&vid_url, dim, dur, None, None, None);

            if let Some(b64) = meta.poster_base64.filter(|s| !s.is_empty())
                && let Ok(jpeg_bytes) = base64::engine::general_purpose::STANDARD.decode(&b64)
            {
                let (_dim_s, bh, th) =
                    blossom_store::extract_image_placeholder_meta(&jpeg_bytes, "image/jpeg").await;
                if bh.is_some() {
                    extracted_blurhash.set(bh.clone());
                }
                if th.is_some() {
                    extracted_thumbhash.set(th.clone());
                }
                imeta::update_video_metadata(&vid_url, dim, dur, None, bh.clone(), th.clone());

                let should_upload_cover = force_cover
                    || (thumbnail_url.peek().trim().is_empty() && !*user_custom_thumbnail.peek());
                if should_upload_cover && *HAS_SIGNER.peek() {
                    match blossom_store::upload_image_with_meta(
                        jpeg_bytes,
                        "image/jpeg".to_string(),
                        82,
                        None,
                    )
                    .await
                    {
                        Ok(uploaded) => {
                            if !extract_guard.is_stale(tok)
                                && (force_cover
                                    || (thumbnail_url.peek().trim().is_empty()
                                        && !*user_custom_thumbnail.peek()))
                            {
                                let final_bh = uploaded.blurhash.or(bh);
                                let final_th = uploaded.thumbhash.or(th);
                                if final_bh.is_some() {
                                    extracted_blurhash.set(final_bh.clone());
                                }
                                if final_th.is_some() {
                                    extracted_thumbhash.set(final_th.clone());
                                }
                                thumbnail_url.set(uploaded.url.clone());
                                show_thumbnail_uploader.set(false);
                                if force_cover {
                                    user_custom_thumbnail.set(true);
                                    auto_cover_generated.set(false);
                                    toast.success(
                                        "Cover frame captured".to_string(),
                                        ToastOptions::new(),
                                    );
                                } else {
                                    auto_cover_generated.set(true);
                                }
                                imeta::update_video_metadata(
                                    &vid_url,
                                    dim,
                                    dur,
                                    Some(uploaded.url),
                                    final_bh,
                                    final_th,
                                );
                            }
                        }
                        Err(e) => {
                            log::warn!("Cover poster Blossom upload skipped/failed: {e}");
                            if force_cover {
                                toast.error(
                                    format!("Failed to upload captured frame: {e}"),
                                    ToastOptions::new(),
                                );
                            }
                        }
                    }
                }
            } else if force_cover {
                toast.info(
                    "Browser blocked frame capture for this cross-origin video. Upload a custom thumbnail instead."
                        .to_string(),
                    ToastOptions::new(),
                );
            }

            extracting_meta.set(false);
            capturing_frame.set(false);
        });
    };

    let handle_video_uploaded = move |url: String| {
        let _ = extract_guard.bump();
        extracted_dim.set(None);
        extracted_duration.set(None);
        extracted_blurhash.set(None);
        extracted_thumbhash.set(None);
        meta_extracted_for_url.set(None);
        auto_cover_generated.set(false);
        user_custom_thumbnail.set(false);
        *pending_video_seed_for_upload.borrow_mut() = None;
        video_url.set(Some(url));
        show_video_uploader.set(false);
    };

    let handle_thumbnail_uploaded = move |url: String| {
        user_custom_thumbnail.set(true);
        auto_cover_generated.set(false);
        thumbnail_url.set(url.clone());
        show_thumbnail_uploader.set(false);
        if let Some(vid_url) = video_url.peek().clone() {
            let thumb_meta = imeta::peek_attachment(&url);
            let bh = thumb_meta
                .as_ref()
                .and_then(|m| m.blurhash.clone())
                .or_else(|| extracted_blurhash.peek().clone());
            let th = thumb_meta
                .as_ref()
                .and_then(|m| m.thumbhash.clone())
                .or_else(|| extracted_thumbhash.peek().clone());
            if bh.is_some() {
                extracted_blurhash.set(bh.clone());
            }
            if th.is_some() {
                extracted_thumbhash.set(th.clone());
            }
            imeta::update_video_metadata(
                &vid_url,
                *extracted_dim.peek(),
                *extracted_duration.peek(),
                Some(url),
                bh,
                th,
            );
        }
    };

    let handle_publish = move |_| {
        if !can_publish {
            return;
        }
        let publish_kind = *active_kind.peek();
        let publish_portrait = publish_kind.is_portrait();
        let title_val = title.read().trim().to_string();
        let description_val = description.read().clone();
        let video_url_val = video_url.read().clone().unwrap_or_default();
        let alt_val = video_alt.read().trim().to_string();
        if !alt_val.is_empty() {
            imeta::set_alt_text(&video_url_val, Some(alt_val));
        }
        let thumbnail_url_val = thumbnail_url.read().trim().to_string();
        imeta::update_video_metadata(
            &video_url_val,
            *extracted_dim.peek(),
            *extracted_duration.peek(),
            (!thumbnail_url_val.is_empty()).then_some(thumbnail_url_val.clone()),
            extracted_blurhash.peek().clone(),
            extracted_thumbhash.peek().clone(),
        );
        let tags_vec = hashtags.read().clone();
        let opts = nostr_opts.read().to_publish_options();

        is_publishing.set(true);
        error_message.set(None);
        let toast_api = toast;
        spawn(async move {
            match nostr_client::publish_video_with_options(
                title_val,
                description_val,
                video_url_val,
                thumbnail_url_val,
                tags_vec,
                publish_portrait,
                opts,
            )
            .await
            {
                Ok(res) => {
                    log::info!("Video published successfully: {}", res.event_id);
                    show_queued_toast(toast_api, if publish_portrait { "Vert" } else { "Video" });
                    unsaved.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    navigator.push(publish_kind.back_route());
                }
                Err(e) => {
                    log::error!("Failed to publish video: {}", e);
                    error_message.set(Some(format!("Failed to publish: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    let (preview_box, video_class, thumbnail_class) = kind.preview_classes();
    let (title_placeholder, description_placeholder, tag_suggestions) = kind.placeholders();

    let dim_val = *extracted_dim.read();
    let dur_val = *extracted_duration.read();
    let bh_val = extracted_blurhash.read().clone();
    let th_val = extracted_thumbhash.read().clone();

    // Orientation-kind mismatch detection (strict aspect ratio check).
    let mismatch_suggestion: Option<(VideoKind, String)> = dim_val.and_then(|(w, h)| {
        if kind == VideoKind::Short && w > h {
            Some((
                VideoKind::Video,
                format!("This video is landscape ({w}×{h}). Switch to Landscape Video (Kind 34235)?"),
            ))
        } else if kind == VideoKind::Video && h > w {
            Some((
                VideoKind::Short,
                format!("This video is vertical ({w}×{h}). Switch to Portrait Vert (Kind 34236)?"),
            ))
        } else {
            None
        }
    });

    let preview_tags: Vec<Vec<String>> = {
        let mut t = Vec::new();
        let title_trim = title.read().trim().to_string();
        if !title_trim.is_empty() {
            t.push(vec!["title".to_string(), title_trim]);
        }
        t.push(vec![
            "published_at".to_string(),
            crate::platform::timestamp::now_secs().to_string(),
        ]);
        if let Some(d) = dur_val {
            t.push(vec!["duration".to_string(), format!("{}", d.round() as u64)]);
        }
        if let Some(ref url) = *video_url.read() {
            let mut imeta_tag = vec!["imeta".to_string()];
            if let Some(mut fields) = imeta::peek_imeta_fields_for(url) {
                fields.retain(|f| !f.starts_with("image ") && !f.starts_with("alt "));
                if !thumbnail_url.read().trim().is_empty() {
                    fields.push(format!("image {}", thumbnail_url.read().trim()));
                }
                if !video_alt.read().trim().is_empty() {
                    fields.push(format!("alt {}", video_alt.read().trim()));
                }
                imeta_tag.extend(fields);
            } else {
                imeta_tag.push(format!("url {url}"));
                if let Some((w, h)) = dim_val {
                    imeta_tag.push(format!("dim {w}x{h}"));
                }
                if let Some(d) = dur_val {
                    imeta_tag.push(format!("duration {:.2}", d));
                }
                if !thumbnail_url.read().trim().is_empty() {
                    imeta_tag.push(format!("image {}", thumbnail_url.read().trim()));
                }
                if let Some(ref bh) = bh_val {
                    imeta_tag.push(format!("blurhash {bh}"));
                }
                if let Some(ref th) = th_val {
                    imeta_tag.push(format!("thumbhash {th}"));
                }
                if !video_alt.read().trim().is_empty() {
                    imeta_tag.push(format!("alt {}", video_alt.read().trim()));
                }
            }
            t.push(imeta_tag);
        }
        for tag in hashtags.read().iter() {
            t.push(vec!["t".to_string(), tag.clone()]);
        }
        t
    };

    rsx! {
        ComposerShell {
            action_icon: Some(kind.action_icon()),
            action_accent: Some(kind.action_accent()),
            title: kind.heading().to_string(),
            subtitle: Some(kind.subtitle().to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(kind.back_route()),
            submit_label: if is_portrait { "Publish Vert".to_string() } else { "Publish Video".to_string() },
            submitting_label: "Publishing...".to_string(),
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),

            ComposerCard {
                title: Some(kind.video_label().to_string()),
                description: Some("Upload your video to Blossom (up to 100 MB). Resolution, duration, cover image, BlurHash/ThumbHash, and NIP-92 imeta tags are extracted automatically.".to_string()),
                if let Some(url) = video_url.read().as_ref() {
                    div { class: "{preview_box}",
                        video {
                            id: COMPOSER_VIDEO_ID,
                            src: "{url}",
                            class: "{video_class}",
                            controls: true,
                            crossorigin: "anonymous",
                            onloadedmetadata: {
                                let url_meta = url.clone();
                                move |_| {
                                    if meta_extracted_for_url.peek().as_deref() == Some(url_meta.as_str()) {
                                        return;
                                    }
                                    meta_extracted_for_url.set(Some(url_meta.clone()));
                                    run_extract(url_meta.clone(), None, false);
                                }
                            },
                        }

                        // Extracted Metadata Pills
                        div { class: "flex flex-wrap items-center gap-1.5 w-full text-xs",
                            if *extracting_meta.read() {
                                span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted text-muted-foreground",
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                    "Extracting metadata & cover..."
                                }
                            }
                            if let Some((w, h)) = dim_val {
                                span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-foreground font-medium tabular-nums",
                                    FilmIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                    "{w}×{h}"
                                }
                            }
                            if let Some(lbl) = dur_val.and_then(format_video_duration) {
                                span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-foreground font-medium tabular-nums",
                                    ClockIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                    "{lbl}"
                                }
                            }
                            if *auto_cover_generated.read() {
                                span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-medium",
                                    SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Auto cover + placeholder ready"
                                }
                            }
                        }

                        // Stateful Orientation-Kind Guard Banner
                        if let Some((suggested_kind, msg)) = mismatch_suggestion.clone() {
                            div { class: "w-full rounded-xl border border-amber-500/35 bg-amber-500/10 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                                div { class: "flex items-center gap-2 text-amber-800 dark:text-amber-200",
                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 text-amber-500".to_string() }
                                    span { "{msg}" }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1 rounded-full bg-amber-500 text-black font-semibold hover:bg-amber-400 transition cursor-pointer shrink-0",
                                    onclick: move |_| active_kind.set(suggested_kind),
                                    if suggested_kind == VideoKind::Short {
                                        "Switch to Vert"
                                    } else {
                                        "Switch to Video"
                                    }
                                }
                            }
                        }

                        div { class: "flex items-center justify-between gap-2 w-full",
                            input {
                                r#type: "text",
                                value: "{video_alt}",
                                placeholder: "Accessibility description (NIP-92 alt, optional)...",
                                class: "flex-1 px-3 py-1.5 text-xs rounded-xl bg-background border border-border focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                oninput: move |e| video_alt.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl text-xs font-medium text-destructive hover:bg-destructive/10 transition cursor-pointer shrink-0",
                                onclick: move |_| {
                                    let _ = extract_guard.bump();
                                    video_url.set(None);
                                    video_alt.set(String::new());
                                    extracted_dim.set(None);
                                    extracted_duration.set(None);
                                    extracted_blurhash.set(None);
                                    extracted_thumbhash.set(None);
                                    meta_extracted_for_url.set(None);
                                    if *auto_cover_generated.peek() {
                                        thumbnail_url.set(String::new());
                                        auto_cover_generated.set(false);
                                    }
                                    show_video_uploader.set(true);
                                },
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Remove"
                            }
                        }
                    }
                } else if *show_video_uploader.read() {
                    {
                        let initial_video_file = pending_video_seed.borrow_mut().take();
                        rsx! {
                            MediaUploader {
                                accept: "video/*",
                                max_bytes: 100 * 1024 * 1024,
                                button_label: "Upload Video".to_string(),
                                initial_file: initial_video_file,
                                on_upload: handle_video_uploaded,
                            }
                        }
                    }
                }

                // Cover thumbnail section with "Use current video frame" + custom Blossom upload
                div { class: "pt-3 border-t border-border/70 space-y-2.5",
                    div { class: "flex flex-wrap items-center justify-between gap-2",
                        span { class: "text-xs font-semibold text-foreground", "Cover Thumbnail" }
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            if let Some(vid_url) = video_url.read().clone() {
                                button {
                                    r#type: "button",
                                    disabled: *capturing_frame.read() || *extracting_meta.read(),
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-accent hover:bg-accent/80 text-foreground transition disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| {
                                        run_extract(vid_url.clone(), Some(-1.0), true);
                                    },
                                    if *capturing_frame.read() {
                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                        span { "Capturing..." }
                                    } else {
                                        CameraIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "Use current video frame" }
                                    }
                                }
                            }
                            if !*show_thumbnail_uploader.read() {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold text-blue-500 bg-blue-500/10 hover:bg-blue-500/20 transition cursor-pointer",
                                    onclick: move |_| show_thumbnail_uploader.set(true),
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    if thumbnail_url.read().is_empty() {
                                        "Upload thumbnail"
                                    } else {
                                        "Replace thumbnail"
                                    }
                                }
                            }
                        }
                    }
                    if !thumbnail_url.read().is_empty() && !*show_thumbnail_uploader.read() {
                        div { class: "{preview_box}",
                            img {
                                src: "{thumbnail_url}",
                                alt: "Video cover thumbnail",
                                class: "{thumbnail_class}",
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                onclick: move |_| {
                                    user_custom_thumbnail.set(true);
                                    auto_cover_generated.set(false);
                                    thumbnail_url.set(String::new());
                                    show_thumbnail_uploader.set(false);
                                },
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Remove thumbnail"
                            }
                        }
                    } else if *show_thumbnail_uploader.read() {
                        MediaUploader {
                            accept: "image/*",
                            button_label: "Upload Thumbnail".to_string(),
                            on_upload: handle_thumbnail_uploaded,
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Details".to_string()),
                ComposerField {
                    label: "Title".to_string(),
                    required: true,
                    counter: Some(format!("{}", title.read().chars().count())),
                    input {
                        r#type: "text",
                        disabled: *is_publishing.read(),
                        class: "w-full px-3.5 py-2.5 text-base bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 transition",
                        placeholder: "{title_placeholder}",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Description".to_string(),
                    MentionAutocomplete {
                        content: description,
                        on_input: move |val: String| description.set(val),
                        placeholder: description_placeholder.to_string(),
                        rows: 4,
                        class: "w-full p-3 text-sm sm:text-base bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-none transition".to_string(),
                        disabled: *is_publishing.read(),
                    }
                }
                ComposerField {
                    label: "Hashtags".to_string(),
                    ComposerTagChips {
                        tags: hashtags,
                        placeholder: "Add tags...".to_string(),
                        suggestions: tag_suggestions,
                        disabled: *is_publishing.read(),
                    }
                }
            }

            ComposerCard {
                title: Some("Nostr Publishing Options".to_string()),
                NostrPublishOptionsBar {
                    state: nostr_opts,
                    caps: NostrOptionsCaps::MEDIA,
                    event_kind: kind.event_kind(),
                    preview_tags,
                    disabled: *is_publishing.read(),
                }
            }
        }
    }
}
