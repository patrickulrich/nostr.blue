//! Streamlined Photo Composer (Public NIP-68 · Kind 20 + E2E-encrypted Close Friends).
//!
//! Features:
//! - Public ↔ Close Friends emerald audience switcher (with 1-click Manage Close Friends)
//! - Optional title (per NIP-68) — publishing only requires ≥ 1 photo
//! - Multi-file local photo staging + pre-upload `PhotoCropModal` (aspect crop,
//!   rotate 90°, flip horizontal), reorder, per-photo `+ ALT`, and optional URL paste
//! - Pre-strip JPEG EXIF GPS detection offering one-click coarse city/geohash tagging
//!   (raw EXIF is always stripped before upload)
//! - "Use my location" button + coarse 5-char geohash (`g` pyramid)
//! - "With people" (`p`-tag) picker for public moments

use std::collections::HashMap;

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use nostrblue_protocol::media_strip::extract_jpeg_exif_gps;

use crate::components::icons::{
    CameraIcon, ChevronLeftAltIcon, ChevronRightAltIcon, EditIcon, GlobeIcon, LockIcon,
    MapPinIcon, PlusIcon, SpinnerIcon, StarFilledIcon, TrashIcon, UploadIcon, UsersIcon, XIcon,
};
use crate::components::toast::show_queued_toast;
use crate::components::{
    CloseFriendsModal, ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell,
    ComposerTagChips, ComposerWidth, MentionAutocomplete, NostrOptionsCaps, NostrOptionsState,
    NostrPublishOptionsBar, PhotoCropModal, RichContent, SegmentedOption,
};
use crate::hooks::{
    calculate_multi_hash, use_file_picker, use_unsaved_changes, FileSpec, PickedFile,
};
use crate::routes::Route;
use crate::stores::close_friends_store::delivery::{
    publish_close_friends_photo, CloseFriendsMediaPayload, DeliveryPhase, DeliveryProgress,
    PublishCloseFriendsPhotoParams,
};
use crate::stores::close_friends_store::list::ensure_close_friends_loaded;
use crate::stores::close_friends_store::CLOSE_FRIENDS_MEMBERS;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::media::blossom_store;
use crate::stores::nostr_client::{self, PicturePublishParams, HAS_SIGNER};
use crate::stores::{auth_store, profiles};
use crate::utils::truncate_pubkey;

const IMAGE_SPEC: FileSpec = FileSpec {
    accept: "image/*",
    max_bytes: 20 * 1024 * 1024,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhotoAudience {
    Public,
    CloseFriends,
}

#[derive(Clone, Debug)]
struct StagedPhoto {
    id: u64,
    /// Present for locally picked photos (supports crop/rotate/flip and Close Friends E2E encryption).
    local: Option<LocalStagedBytes>,
    /// Present when pasted as an external HTTPS URL or already uploaded.
    remote_url: Option<String>,
    /// Preview URI (`blob:` on web or `data:` / HTTPS URL).
    preview_url: String,
    preview_is_object_url: bool,
    alt: String,
    dim: Option<(u32, u32)>,
}

#[derive(Clone, Debug)]
struct LocalStagedBytes {
    bytes: Vec<u8>,
    mime_type: String,
}

#[derive(Clone, Debug)]
struct CachedBlossomUpload {
    url: String,
    attachment: crate::stores::media::imeta::ImetaAttachment,
}

/// Deterministic local file identity key (`<mime>:<sha256>`) used to cache
/// uploaded Blossom artifacts across publish retries without serving stale
/// uploads after crop/rotate edits.
fn local_file_identity_hash(bytes: &[u8], mime_type: &str) -> String {
    let sha = blossom_store::calculate_sha256(bytes);
    format!("{}:{sha}", mime_type.trim().to_ascii_lowercase())
}

/// Maximum raw byte size allowed for an inline base64 `data:` preview fallback
/// when `platform::download::create_object_url` is unavailable (native targets).
/// Larger files skip inline base64 DOM injection while remaining staged for
/// upload & publishing.
const MAX_INLINE_DATA_URI_BYTES: usize = 4 * 1024 * 1024;

fn make_preview_uri(bytes: &[u8], mime: &str) -> (String, bool) {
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
pub fn PhotoNew() -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let picker = use_file_picker();
    let camera_picker = use_file_picker();

    let mut audience = use_signal(|| PhotoAudience::Public);
    let mut title = use_signal(String::new);
    let mut caption = use_signal(String::new);
    let mut staged = use_signal(Vec::<StagedPhoto>::new);
    let mut blossom_upload_cache = use_signal(HashMap::<String, CachedBlossomUpload>::new);
    let mut next_photo_id = use_signal(|| 1u64);
    let mut editing_crop_idx = use_signal(|| Option::<usize>::None);
    let mut paste_url_input = use_signal(String::new);
    let mut show_paste_url = use_signal(|| false);

    let hashtags = use_signal(Vec::<String>::new);
    let mut location = use_signal(String::new);
    let mut geohash_val = use_signal(|| Option::<String>::None);
    let mut locating = use_signal(|| false);
    let mut exif_gps_suggestion = use_signal(|| Option::<(f64, f64)>::None);

    let mut tagged_people = use_signal(Vec::<String>::new);
    let mut people_query = use_signal(String::new);
    let mut following_contacts = use_signal(Vec::<String>::new);

    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut preview_mode = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut delivery_progress = use_signal(|| Option::<DeliveryProgress>::None);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut show_cf_modal = use_signal(|| false);

    // Load Close Friends list & followed contacts lazily when signed in
    let has_signer = *HAS_SIGNER.read();
    use_effect(use_reactive!(|has_signer| {
        if has_signer {
            spawn(async move {
                let _ = ensure_close_friends_loaded().await;
                if let Some(me) = auth_store::get_pubkey()
                    && let Ok(contacts) = nostr_client::fetch_contacts(me).await
                {
                    following_contacts.set(contacts);
                }
            });
        }
    }));

    // Revoke local preview ObjectURLs on unmount
    use_drop(move || {
        for item in staged.peek().iter() {
            if item.preview_is_object_url {
                crate::platform::download::revoke_object_url(Some(&item.preview_url));
            }
        }
    });

    let content_hash = use_memo(move || {
        let images = staged
            .read()
            .iter()
            .map(|m| format!("{}:{}:{}", m.id, m.preview_url, m.alt))
            .collect::<Vec<_>>()
            .join("\n");
        let tags_str = hashtags.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &caption.read(),
            &images,
            &tags_str,
            &location.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let cur_audience = *audience.read();
    let is_cf = cur_audience == PhotoAudience::CloseFriends;
    let cf_count = CLOSE_FRIENDS_MEMBERS.read().len();
    let staged_len = staged.read().len();
    let has_unencryptable_remote = is_cf && staged.read().iter().any(|s| s.local.is_none());

    // Title is OPTIONAL per NIP-68 — only >= 1 photo + signer required!
    let can_publish = staged_len > 0
        && !*is_publishing.read()
        && has_signer
        && (!is_cf || (cf_count > 0 && !has_unencryptable_remote));

    let ingest_picked = use_callback(move |files: Vec<Result<PickedFile, String>>| {
        for res in files {
            match res {
                Ok(file) => {
                    // Check for JPEG EXIF GPS before stripping so we can offer an opt-in city chip
                    if exif_gps_suggestion.peek().is_none()
                        && location.peek().trim().is_empty()
                        && let Some(coords) = extract_jpeg_exif_gps(&file.bytes)
                    {
                        exif_gps_suggestion.set(Some(coords));
                    }
                    let (preview_url, preview_is_object_url) =
                        make_preview_uri(&file.bytes, &file.mime_type);
                    let id = {
                        let mut cur = next_photo_id.write();
                        let val = *cur;
                        *cur += 1;
                        val
                    };
                    staged.write().push(StagedPhoto {
                        id,
                        local: Some(LocalStagedBytes {
                            bytes: file.bytes,
                            mime_type: file.mime_type,
                        }),
                        remote_url: None,
                        preview_url,
                        preview_is_object_url,
                        alt: String::new(),
                        dim: None,
                    });
                }
                Err(e) => {
                    toast.error(e, ToastOptions::new());
                }
            }
        }
    });

    // Consume one-shot incoming OS share seed into local staging (preserving
    // EXIF GPS detection, crop/rotate/flip, and Public / Close Friends modes).
    use_effect(move || {
        if let Some((seed_title, seed_caption, seed_files)) =
            crate::stores::ui::incoming_share::take_photo_seed()
        {
            if let Some(t) = seed_title {
                let title_empty = title.peek().trim().is_empty();
                if title_empty {
                    title.set(t);
                }
            }
            if let Some(c) = seed_caption {
                let caption_empty = caption.peek().trim().is_empty();
                if caption_empty {
                    caption.set(c);
                }
            }
            if !seed_files.is_empty() {
                let results: Vec<Result<PickedFile, String>> =
                    seed_files.into_iter().map(Ok).collect();
                ingest_picked.call(results);
            }
        }
    });

    let apply_coords_to_location = use_callback(move |(lat, lon): (f64, f64)| {
        locating.set(true);
        spawn(async move {
            if let Ok(gh) = geohash::encode(geohash::Coord { x: lon, y: lat }, 5) {
                geohash_val.set(Some(gh));
            }
            if let Ok(Some(geo)) =
                nostrblue_services_api::geocoding::reverse_geocode_city(lat, lon).await
            {
                let label = geo
                    .city
                    .filter(|c| !c.trim().is_empty())
                    .unwrap_or(geo.display_name);
                if !label.trim().is_empty() {
                    location.set(label);
                }
            }
            exif_gps_suggestion.set(None);
            locating.set(false);
        });
    });

    let handle_use_my_location = move |_| {
        if *locating.peek() {
            return;
        }
        locating.set(true);
        spawn(async move {
            match crate::platform::geolocation::get_current_position().await {
                Ok((lat, lon)) => {
                    apply_coords_to_location.call((lat, lon));
                }
                Err(e) => {
                    toast.error(format!("Location unavailable: {e}"), ToastOptions::new());
                    locating.set(false);
                }
            }
        });
    };

    let handle_publish = move |_| {
        if !can_publish {
            return;
        }
        let audience_now = *audience.peek();
        let title_val = title.read().trim().to_string();
        let caption_val = caption.read().clone();
        let staged_snap = staged.read().clone();
        let tags_vec = hashtags.read().clone();
        let location_val = location.read().trim().to_string();
        let gh_opt = geohash_val.read().clone();
        let people_vec = tagged_people.read().clone();
        let opts = nostr_opts.read().to_publish_options();

        is_publishing.set(true);
        error_message.set(None);
        delivery_progress.set(None);
        let toast_api = toast;

        spawn(async move {
            if audience_now == PhotoAudience::CloseFriends {
                let payloads: Vec<CloseFriendsMediaPayload> = staged_snap
                    .into_iter()
                    .filter_map(|item| {
                        let local = item.local?;
                        Some(CloseFriendsMediaPayload {
                            bytes: local.bytes,
                            mime_type: local.mime_type,
                            alt: (!item.alt.trim().is_empty()).then_some(item.alt),
                            preview_bytes: None,
                            dim_hint: item.dim,
                        })
                    })
                    .collect();

                let params = PublishCloseFriendsPhotoParams {
                    title: (!title_val.is_empty()).then_some(title_val),
                    caption: caption_val,
                    media: payloads,
                    hashtags: tags_vec,
                    location: (!location_val.is_empty()).then_some(location_val),
                    geohash: gh_opt,
                    content_warning: opts.content_warning.clone(),
                };
                match publish_close_friends_photo(params, |prog| {
                    delivery_progress.set(Some(prog));
                })
                .await
                {
                    Ok(report) => {
                        let msg = if report.skipped_unreachable.is_empty() {
                            format!(
                                "Encrypted photo sent to {} Close Friend{}",
                                report.delivered,
                                if report.delivered == 1 { "" } else { "s" }
                            )
                        } else {
                            format!(
                                "Sent to {} Close Friends ({} skipped — no inbox relays)",
                                report.delivered,
                                report.skipped_unreachable.len()
                            )
                        };
                        toast_api.success(msg, ToastOptions::new());
                        unsaved.mark_saved(*content_hash.peek());
                        is_publishing.set(false);
                        navigator.push(Route::Photos {});
                    }
                    Err(e) => {
                        error_message.set(Some(e));
                        is_publishing.set(false);
                    }
                }
            } else {
                // Public NIP-68 flow: upload any locally staged photos to Blossom first,
                // reusing cached Blossom artifacts keyed by local file identity across retries.
                let mut final_urls = Vec::with_capacity(staged_snap.len());
                let mut all_blossom_uploads = true;
                for item in staged_snap {
                    if let Some(url) = item.remote_url {
                        all_blossom_uploads = false;
                        if !item.alt.trim().is_empty() {
                            crate::stores::media::imeta::set_alt_text(&url, Some(item.alt));
                        }
                        final_urls.push(url);
                    } else if let Some(local) = item.local {
                        let identity_key = local_file_identity_hash(&local.bytes, &local.mime_type);
                        let cached_opt = blossom_upload_cache.peek().get(&identity_key).cloned();
                        if let Some(cached) = cached_opt {
                            let mut attachment = cached.attachment;
                            if attachment.dim.is_none() {
                                attachment.dim = item.dim;
                            }
                            let trimmed_alt = item.alt.trim();
                            attachment.alt = (!trimmed_alt.is_empty()).then(|| trimmed_alt.to_string());
                            crate::stores::media::imeta::register_attachment(attachment);
                            final_urls.push(cached.url);
                        } else {
                            match blossom_store::upload_image_with_meta(
                                local.bytes,
                                local.mime_type,
                                88,
                                None,
                            )
                            .await
                            {
                                Ok(meta) => {
                                    let url = meta.url.clone();
                                    let mut attachment: crate::stores::media::imeta::ImetaAttachment =
                                        meta.into();
                                    if attachment.dim.is_none() {
                                        attachment.dim = item.dim;
                                    }
                                    let trimmed_alt = item.alt.trim();
                                    if !trimmed_alt.is_empty() {
                                        attachment.alt = Some(trimmed_alt.to_string());
                                    }
                                    blossom_upload_cache.write().insert(
                                        identity_key,
                                        CachedBlossomUpload {
                                            url: url.clone(),
                                            attachment: attachment.clone(),
                                        },
                                    );
                                    crate::stores::media::imeta::register_attachment(attachment);
                                    final_urls.push(url);
                                }
                                Err(e) => {
                                    error_message.set(Some(format!("Upload failed: {e}")));
                                    is_publishing.set(false);
                                    return;
                                }
                            }
                        }
                    }
                }

                match nostr_client::publish_picture_moment(PicturePublishParams {
                    title: (!title_val.is_empty()).then_some(title_val),
                    caption: caption_val,
                    image_urls: final_urls,
                    hashtags: tags_vec,
                    location: (!location_val.is_empty()).then_some(location_val),
                    geohash: gh_opt,
                    tagged_pubkeys: people_vec,
                    image_annotations: HashMap::new(),
                    image_service: all_blossom_uploads.then(|| "blossom".to_string()),
                    options: opts,
                })
                .await
                {
                    Ok(_) => {
                        blossom_upload_cache.write().clear();
                        show_queued_toast(toast_api, "Photo");
                        unsaved.mark_saved(*content_hash.peek());
                        is_publishing.set(false);
                        navigator.push(Route::Photos {});
                    }
                    Err(e) => {
                        error_message.set(Some(format!("Failed to publish: {e}")));
                        is_publishing.set(false);
                    }
                }
            }
        });
    };

    // Matching contacts for "With people" picker
    let pq_lower = people_query.read().trim().to_ascii_lowercase();
    let people_suggestions: Vec<String> = if !pq_lower.is_empty() {
        let mut matches: Vec<String> = following_contacts
            .read()
            .iter()
            .filter(|pk| !tagged_people.read().contains(pk))
            .filter(|pk| {
                if pk.to_ascii_lowercase().contains(&pq_lower) {
                    return true;
                }
                profiles::get_profile(pk).is_some_and(|p| {
                    p.display_name
                        .as_deref()
                        .or(p.name.as_deref())
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&pq_lower))
                })
            })
            .take(6)
            .cloned()
            .collect();
        if let Ok(parsed) = PublicKey::parse(people_query.read().trim()) {
            let hex = parsed.to_hex();
            if !tagged_people.read().contains(&hex) && !matches.contains(&hex) {
                matches.insert(0, hex);
            }
        }
        matches
    } else {
        Vec::new()
    };

    let preview_tags: Vec<Vec<String>> = {
        let mut t = Vec::new();
        if !title.read().trim().is_empty() {
            t.push(vec!["title".to_string(), title.read().trim().to_string()]);
        }
        if !location.read().trim().is_empty() {
            t.push(vec!["location".to_string(), location.read().trim().to_string()]);
        }
        if let Some(ref gh) = *geohash_val.read() {
            t.push(vec!["g".to_string(), gh.clone()]);
        }
        for tag in hashtags.read().iter() {
            t.push(vec!["t".to_string(), tag.clone()]);
        }
        t
    };

    let input_id = picker.input_id();
    let camera_input_id = camera_picker.input_id();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Photo),
            title: "Share Photo".to_string(),
            subtitle: Some(if is_cf {
                format!("Close Friends · End-to-end encrypted · {cf_count} people")
            } else {
                "NIP-68 · Kind 20 · Blossom + imeta".to_string()
            }),
            width: ComposerWidth::Standard,
            back_route: Some(Route::Photos {}),
            submit_label: if is_cf {
                "Share to Close Friends".to_string()
            } else {
                "Post Photo".to_string()
            },
            submitting_label: if is_cf {
                "Encrypting & sending…".to_string()
            } else {
                "Publishing…".to_string()
            },
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            has_unsaved_changes: *unsaved.is_dirty.read(),
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            header_actions: Some(rsx! {
                ComposerSegmentedControl {
                    compact: true,
                    options: vec![
                        SegmentedOption::new("write", "Compose"),
                        SegmentedOption::new("preview", "Preview"),
                    ],
                    value: if *preview_mode.read() { "preview".to_string() } else { "write".to_string() },
                    on_change: move |v: String| preview_mode.set(v == "preview"),
                }
            }),

            // Hidden multi-file gallery input for Web
            input {
                id: "{input_id}",
                r#type: "file",
                accept: "image/*",
                multiple: true,
                class: "hidden",
                onchange: move |_| {
                    picker.take_input_multiple(IMAGE_SPEC, move |files| {
                        ingest_picked.call(files);
                    });
                },
            }

            // Hidden direct camera capture input (rear camera on mobile browsers/WebViews)
            input {
                id: "{camera_input_id}",
                r#type: "file",
                accept: "image/*",
                capture: "environment",
                class: "hidden",
                onchange: move |_| {
                    camera_picker.take_input(IMAGE_SPEC, move |res| {
                        ingest_picked.call(vec![res]);
                    });
                },
            }

            // Audience Switcher (Public ↔ Close Friends)
            div { class: "flex flex-wrap items-center justify-between gap-2 p-2.5 rounded-2xl bg-card border border-border/70",
                div { class: "inline-flex items-center p-1 rounded-full bg-muted/70 gap-1",
                    button {
                        r#type: "button",
                        disabled: *is_publishing.read(),
                        class: if !is_cf {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| audience.set(PhotoAudience::Public),
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        "Public"
                    }
                    button {
                        r#type: "button",
                        disabled: *is_publishing.read(),
                        class: if is_cf {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-emerald-600 text-white shadow-2xs transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-emerald-600 dark:hover:text-emerald-400 transition cursor-pointer"
                        },
                        onclick: move |_| audience.set(PhotoAudience::CloseFriends),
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

            if is_cf && has_unencryptable_remote {
                div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs text-amber-800 dark:text-amber-300",
                    "Close Friends encrypts local photo files before upload. Remove pasted public URLs or switch back to Public."
                }
            }

            // Live Close Friends delivery progress bar
            if let Some(prog) = delivery_progress.read().as_ref()
                && *is_publishing.read()
            {
                div { class: "p-3.5 rounded-2xl bg-emerald-500/10 border border-emerald-500/25 space-y-1.5",
                    div { class: "flex items-center justify-between text-xs font-medium text-emerald-700 dark:text-emerald-300",
                        span { class: "inline-flex items-center gap-1.5",
                            LockIcon { class: "w-3.5 h-3.5".to_string() }
                            match prog.phase {
                                DeliveryPhase::StrippingAndEncrypting => "Stripping EXIF & encrypting...",
                                DeliveryPhase::UploadingBlobs => "Uploading encrypted blobs...",
                                DeliveryPhase::WrappingAndSending => "Delivering to Close Friends...",
                                DeliveryPhase::Done => "Delivered!",
                            }
                        }
                        span { class: "tabular-nums", "{prog.done} / {prog.total}" }
                    }
                    div { class: "h-1.5 w-full rounded-full bg-emerald-500/20 overflow-hidden",
                        {
                            let pct = (prog.done * 100)
                                .checked_div(prog.total)
                                .map(|p| p.min(100))
                                .unwrap_or(10);
                            rsx! {
                                div {
                                    class: "h-full bg-emerald-500 transition-all duration-200",
                                    style: "width: {pct}%;",
                                }
                            }
                        }
                    }
                }
            }

            if *preview_mode.read() {
                ComposerCard {
                    title: Some("Photo Preview".to_string()),
                    if staged.read().is_empty() {
                        p { class: "text-sm text-muted-foreground italic py-6 text-center",
                            "Add at least one photo to preview your moment."
                        }
                    } else {
                        div {
                            class: if staged.read().len() == 1 {
                                "rounded-xl overflow-hidden border border-border bg-muted/40"
                            } else {
                                "grid grid-cols-2 gap-2"
                            },
                            for item in staged.read().iter() {
                                if item.preview_url.is_empty() {
                                    div {
                                        key: "prev-{item.id}",
                                        class: "w-full h-48 rounded-xl bg-muted flex flex-col items-center justify-center gap-1.5 text-muted-foreground text-xs",
                                        CameraIcon { class: "w-6 h-6".to_string() }
                                        span {
                                            if let Some(ref l) = item.local {
                                                "{crate::utils::format::format_bytes(l.bytes.len())} · Ready to upload"
                                            } else {
                                                "Ready to upload"
                                            }
                                        }
                                    }
                                } else {
                                    img {
                                        key: "prev-{item.id}",
                                        src: "{item.preview_url}",
                                        alt: "{item.alt}",
                                        class: "w-full max-h-[420px] object-cover rounded-xl",
                                    }
                                }
                            }
                        }
                    }
                    if !title.read().trim().is_empty() {
                        h3 { class: "text-base font-semibold text-foreground", "{title}" }
                    }
                    if !caption.read().trim().is_empty() {
                        RichContent {
                            content: caption.read().clone(),
                            tags: Vec::new(),
                            interactive_media: false,
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                        if is_cf {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-medium",
                                StarFilledIcon { class: "w-3 h-3".to_string() }
                                "Close Friends"
                            }
                        }
                        if !location.read().trim().is_empty() {
                            span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-foreground",
                                MapPinIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                "{location}"
                            }
                        }
                        for tag in hashtags.read().iter() {
                            span {
                                key: "prev-tag-{tag}",
                                class: "px-2.5 py-1 rounded-full bg-primary/10 text-primary font-medium",
                                "#{tag}"
                            }
                        }
                    }
                }
            } else {
                // Photos card: multi-pick, edit/crop, reorder, per-photo ALT
                ComposerCard {
                    title: Some("Photos".to_string()),
                    description: Some(if is_cf {
                        "Photos stay on your device until you tap Share — then EXIF is stripped and every image is AES-256-GCM encrypted before upload.".to_string()
                    } else {
                        "Pick one or more photos. Crop, rotate, reorder, or add ALT descriptions before sharing.".to_string()
                    }),
                    div { class: "space-y-3",
                        if !staged.read().is_empty() {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                for (idx, item) in staged.read().iter().enumerate() {
                                    {
                                        let total = staged.read().len();
                                        let has_local = item.local.is_some();
                                        let alt_val = item.alt.clone();
                                        rsx! {
                                            div {
                                                key: "{item.id}",
                                                class: "rounded-xl border border-border bg-muted/20 overflow-hidden flex flex-col",
                                                div { class: "relative aspect-[4/3] bg-black/5 overflow-hidden",
                                                    if item.preview_url.is_empty() {
                                                        div { class: "w-full h-full flex flex-col items-center justify-center gap-1.5 text-muted-foreground text-xs p-3 text-center",
                                                            CameraIcon { class: "w-6 h-6".to_string() }
                                                            span {
                                                                if let Some(ref l) = item.local {
                                                                    "{crate::utils::format::format_bytes(l.bytes.len())} · Ready to upload"
                                                                } else {
                                                                    "Ready to upload"
                                                                }
                                                            }
                                                        }
                                                    } else {
                                                        img {
                                                            src: "{item.preview_url}",
                                                            alt: "{item.alt}",
                                                            class: "w-full h-full object-cover",
                                                        }
                                                    }
                                                    // Top-right actions: Edit/Crop, Reorder, Delete
                                                    div { class: "absolute top-2 right-2 flex items-center gap-1",
                                                        if has_local {
                                                            button {
                                                                r#type: "button",
                                                                class: "p-1.5 rounded-full bg-black/60 hover:bg-black/80 text-white backdrop-blur-xs transition cursor-pointer",
                                                                title: "Crop & rotate",
                                                                aria_label: "Crop and rotate photo",
                                                                onclick: move |_| editing_crop_idx.set(Some(idx)),
                                                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        }
                                                        if idx > 0 {
                                                            button {
                                                                r#type: "button",
                                                                class: "p-1.5 rounded-full bg-black/60 hover:bg-black/80 text-white backdrop-blur-xs transition cursor-pointer",
                                                                title: "Move left",
                                                                onclick: move |_| staged.write().swap(idx, idx - 1),
                                                                ChevronLeftAltIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        }
                                                        if idx + 1 < total {
                                                            button {
                                                                r#type: "button",
                                                                class: "p-1.5 rounded-full bg-black/60 hover:bg-black/80 text-white backdrop-blur-xs transition cursor-pointer",
                                                                title: "Move right",
                                                                onclick: move |_| staged.write().swap(idx, idx + 1),
                                                                ChevronRightAltIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "p-1.5 rounded-full bg-black/60 hover:bg-destructive text-white backdrop-blur-xs transition cursor-pointer",
                                                            title: "Remove photo",
                                                            aria_label: "Remove photo",
                                                            onclick: move |_| {
                                                                let removed = staged.write().remove(idx);
                                                                if removed.preview_is_object_url {
                                                                    crate::platform::download::revoke_object_url(Some(&removed.preview_url));
                                                                }
                                                            },
                                                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                        }
                                                    }
                                                }
                                                div { class: "p-2 border-t border-border/60",
                                                    input {
                                                        r#type: "text",
                                                        value: "{alt_val}",
                                                        placeholder: "ALT description (optional)...",
                                                        disabled: *is_publishing.read(),
                                                        class: "w-full text-xs bg-transparent focus:outline-hidden placeholder:text-muted-foreground/70",
                                                        oninput: move |e| {
                                                            if let Some(slot) = staged.write().get_mut(idx) {
                                                                slot.alt = e.value();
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

                        // Action buttons: Add Photos, Take Photo (direct camera), + optional Paste URL
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                disabled: *is_publishing.read(),
                                class: "inline-flex items-center gap-2 px-4 py-2.5 rounded-xl bg-primary/10 text-primary hover:bg-primary/15 text-sm font-semibold transition cursor-pointer",
                                onclick: move |_| {
                                    picker.pick(IMAGE_SPEC, move |res| {
                                        ingest_picked.call(vec![res]);
                                    });
                                },
                                UploadIcon { class: "w-4 h-4".to_string() }
                                if staged_len == 0 {
                                    "Choose Photos"
                                } else {
                                    "Add More Photos"
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: *is_publishing.read(),
                                class: "inline-flex items-center gap-2 px-3.5 py-2.5 rounded-xl bg-muted hover:bg-accent text-sm font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    camera_picker.pick(IMAGE_SPEC, move |res| {
                                        ingest_picked.call(vec![res]);
                                    });
                                },
                                CameraIcon { class: "w-4 h-4".to_string() }
                                "Take Photo"
                            }
                            if !is_cf {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-2.5 rounded-xl bg-muted hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    onclick: move |_| show_paste_url.with_mut(|v| *v = !*v),
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Paste URL"
                                }
                            }
                        }

                        if *show_paste_url.read() && !is_cf {
                            div { class: "flex items-center gap-2",
                                input {
                                    r#type: "url",
                                    value: "{paste_url_input}",
                                    placeholder: "https://...",
                                    class: "flex-1 px-3 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring",
                                    oninput: move |e| paste_url_input.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 transition cursor-pointer",
                                    onclick: move |_| {
                                        let url = paste_url_input.read().trim().to_string();
                                        if !crate::utils::validation::is_public_media_url(&url) {
                                            toast.error("Enter a valid public HTTPS image URL".to_string(), ToastOptions::new());
                                            return;
                                        }
                                        let id = {
                                            let mut cur = next_photo_id.write();
                                            let v = *cur;
                                            *cur += 1;
                                            v
                                        };
                                        staged.write().push(StagedPhoto {
                                            id,
                                            local: None,
                                            remote_url: Some(url.clone()),
                                            preview_url: url,
                                            preview_is_object_url: false,
                                            alt: String::new(),
                                            dim: None,
                                        });
                                        paste_url_input.set(String::new());
                                        show_paste_url.set(false);
                                    },
                                    "Add"
                                }
                            }
                        }
                    }
                }

                // Story details (caption first, optional title, location + geohash, people, hashtags)
                ComposerCard {
                    title: Some("Moment Details".to_string()),

                    ComposerField {
                        label: "Caption".to_string(),
                        helper: Some("Tell the story behind this shot. Supports @mentions and #hashtags.".to_string()),
                        MentionAutocomplete {
                            content: caption,
                            on_input: move |val: String| caption.set(val),
                            placeholder: "Write about this moment…".to_string(),
                            rows: 3,
                            class: "w-full p-3 text-sm sm:text-base bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring resize-none transition".to_string(),
                            disabled: *is_publishing.read(),
                        }
                    }

                    ComposerField {
                        label: "Title (optional)".to_string(),
                        counter: Some(format!("{}", title.read().chars().count())),
                        input {
                            r#type: "text",
                            disabled: *is_publishing.read(),
                            class: "w-full px-3.5 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring transition",
                            placeholder: "Optional headline",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }

                    // Location + EXIF GPS suggestion + "Use my location"
                    ComposerField {
                        label: "Location (optional)".to_string(),
                        div { class: "space-y-2",
                            if let Some((lat, lon)) = *exif_gps_suggestion.read() {
                                div { class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-amber-500/10 border border-amber-500/25 text-xs",
                                    span { class: "text-foreground/90",
                                        "Photo contains GPS coordinates (stripped on upload). Use its city?"
                                    }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-full bg-amber-500 text-white font-semibold hover:opacity-90 cursor-pointer",
                                            onclick: move |_| apply_coords_to_location.call((lat, lon)),
                                            "Use city"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "p-1 rounded-full hover:bg-black/10 text-muted-foreground cursor-pointer",
                                            onclick: move |_| exif_gps_suggestion.set(None),
                                            XIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                div { class: "relative flex-1",
                                    span { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                                        MapPinIcon { class: "w-4 h-4".to_string() }
                                    }
                                    input {
                                        r#type: "text",
                                        disabled: *is_publishing.read(),
                                        class: "w-full pl-9 pr-3 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring transition",
                                        placeholder: "City or place name",
                                        value: "{location}",
                                        oninput: move |e| location.set(e.value()),
                                    }
                                }
                                button {
                                    r#type: "button",
                                    disabled: *locating.read() || *is_publishing.read(),
                                    class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl bg-muted hover:bg-accent text-xs font-medium text-foreground transition shrink-0 cursor-pointer",
                                    onclick: handle_use_my_location,
                                    if *locating.read() {
                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                    } else {
                                        MapPinIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                    "Current"
                                }
                            }
                            if let Some(ref gh) = *geohash_val.read() {
                                div { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full bg-muted text-[11px] text-muted-foreground",
                                    span { "Coarse region: {gh} (~5km)" }
                                    button {
                                        r#type: "button",
                                        class: "hover:text-foreground cursor-pointer",
                                        onclick: move |_| geohash_val.set(None),
                                        XIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                            }
                        }
                    }

                    // "With people" (p tags) for public posts
                    if !is_cf {
                        ComposerField {
                            label: "With people (optional)".to_string(),
                            div { class: "space-y-2",
                                if !tagged_people.read().is_empty() {
                                    div { class: "flex flex-wrap gap-1.5",
                                        for pk in tagged_people.read().iter() {
                                            {
                                                let label = profiles::get_profile(pk)
                                                    .and_then(|p| p.display_name.or(p.name))
                                                    .filter(|s| !s.trim().is_empty())
                                                    .unwrap_or_else(|| truncate_pubkey(pk));
                                                let pk_rm = pk.clone();
                                                rsx! {
                                                    span {
                                                        key: "{pk}",
                                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-xs font-medium",
                                                        "@{label}"
                                                        button {
                                                            r#type: "button",
                                                            class: "hover:text-destructive cursor-pointer",
                                                            onclick: move |_| {
                                                                tagged_people.write().retain(|x| x != &pk_rm);
                                                            },
                                                            XIcon { class: "w-3 h-3".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "relative",
                                    span { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                                        UsersIcon { class: "w-4 h-4".to_string() }
                                    }
                                    input {
                                        r#type: "text",
                                        value: "{people_query}",
                                        placeholder: "Tag a friend by name or npub...",
                                        disabled: *is_publishing.read(),
                                        class: "w-full pl-9 pr-3 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-ring",
                                        oninput: move |e| people_query.set(e.value()),
                                    }
                                }
                                if !people_suggestions.is_empty() {
                                    div { class: "rounded-xl border border-border bg-background divide-y divide-border/60 overflow-hidden",
                                        for pk in people_suggestions.iter() {
                                            {
                                                let label = profiles::get_profile(pk)
                                                    .and_then(|p| p.display_name.or(p.name))
                                                    .filter(|s| !s.trim().is_empty())
                                                    .unwrap_or_else(|| truncate_pubkey(pk));
                                                let pk_add = pk.clone();
                                                rsx! {
                                                    button {
                                                        key: "{pk}",
                                                        r#type: "button",
                                                        class: "w-full px-3 py-2 text-left text-xs hover:bg-accent flex items-center justify-between cursor-pointer",
                                                        onclick: move |_| {
                                                            if !tagged_people.peek().contains(&pk_add) {
                                                                tagged_people.write().push(pk_add.clone());
                                                            }
                                                            people_query.set(String::new());
                                                        },
                                                        span { class: "font-medium", "{label}" }
                                                        span { class: "text-muted-foreground", "Add" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    ComposerField {
                        label: "Hashtags".to_string(),
                        ComposerTagChips {
                            tags: hashtags,
                            placeholder: "Add hashtag (e.g. photography, sunset)…".to_string(),
                            suggestions: vec![
                                "photography".to_string(),
                                "nostr".to_string(),
                                "nature".to_string(),
                                "art".to_string(),
                                "street".to_string(),
                            ],
                            disabled: *is_publishing.read(),
                        }
                    }
                }

                if !is_cf {
                    ComposerCard {
                        title: Some("Nostr Publishing Options".to_string()),
                        NostrPublishOptionsBar {
                            state: nostr_opts,
                            caps: NostrOptionsCaps::MEDIA,
                            event_kind: 20,
                            preview_tags,
                            disabled: *is_publishing.read(),
                        }
                    }
                }
            }

            // Crop & Rotate Modal
            if let Some(idx) = *editing_crop_idx.read()
                && let Some(item) = staged.read().get(idx).cloned()
                && let Some(local) = item.local
            {
                PhotoCropModal {
                    bytes: local.bytes,
                    mime_type: local.mime_type,
                    on_apply: move |cropped: crate::components::photo_crop_modal::CroppedImage| {
                        let (new_prev, is_obj) =
                            make_preview_uri(&cropped.bytes, &cropped.mime_type);
                        if let Some(slot) = staged.write().get_mut(idx) {
                            if slot.preview_is_object_url {
                                crate::platform::download::revoke_object_url(Some(&slot.preview_url));
                            }
                            slot.local = Some(LocalStagedBytes {
                                bytes: cropped.bytes,
                                mime_type: cropped.mime_type,
                            });
                            slot.preview_url = new_prev;
                            slot.preview_is_object_url = is_obj;
                            slot.dim = cropped.dim;
                        }
                        editing_crop_idx.set(None);
                    },
                    on_cancel: move |_| editing_crop_idx.set(None),
                }
            }

            CloseFriendsModal { show: show_cf_modal }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_file_identity_hash_is_stable_and_sensitive_to_content_and_mime() {
        let a = local_file_identity_hash(b"jpeg-bytes-1", "image/jpeg");
        let a_upper = local_file_identity_hash(b"jpeg-bytes-1", "IMAGE/JPEG");
        let b = local_file_identity_hash(b"jpeg-bytes-cropped", "image/jpeg");
        let c = local_file_identity_hash(b"jpeg-bytes-1", "image/png");
        assert_eq!(a, a_upper);
        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
