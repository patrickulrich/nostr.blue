//! Visual Moment Card (`MomentCard`, backwards-compatible `PhotoCard` wrapper,
//! and `PhotoCardSkeleton`) for public NIP-68 (`kind 20`) and E2E-encrypted
//! Close Friends photo moments.

use std::collections::HashMap;

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Event, PublicKey, ToBech32};
use nostrblue_protocol::nip68::{clamped_aspect, PhotoPost, KIND_PICTURE};
use nostrblue_ui::action_menu::MENU_ITEM_CLASS;

use crate::components::icons::{
    BookmarkIcon, ChevronLeftAltIcon, ChevronRightAltIcon, CopyIcon, DownloadIcon,
    ExternalLinkIcon, FlagIcon, HeartIcon, LockIcon, MapPinIcon, MessageCircleIcon, Repeat2Icon,
    SendIcon, ShareIcon, SpinnerIcon, StarFilledIcon, UserIcon, XCircleIcon,
};
use crate::components::{
    ActionMenuPanel, ActionMenuTrigger, AuthorHeader, EncryptedMediaImage, NoteFollowReportBanner,
    PinSaveButton, QuickZapButton, ReactionButton, ReportModal, ResilientImage, RichContent,
    SensitiveGuard, WotAuthorCue, ZapModal,
};
use crate::hooks::{
    apply_global_interaction_delta, get_global_interaction, use_author_metadata, use_follow_action,
    use_reaction, FollowMenuItem, UseGlobalInteraction,
};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::bookmarks;
use crate::stores::close_friends_store::delivery::{send_private_comment, send_private_reaction};
use crate::stores::close_friends_store::{CLOSE_FRIENDS_INTERACTIONS, CLOSE_FRIENDS_REVISION};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::nostr_client::{
    publish_nip22_comment_tracked, publish_repost, HAS_SIGNER,
};
use crate::stores::social::content_policy::use_metadata_visibility;
use crate::stores::{auth_store, profiles};
use crate::utils::{format_relative_time_or, truncate_pubkey};

fn detect_photo_mime_and_ext(bytes: &[u8], url: &str) -> (&'static str, &'static str) {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ("image/png", "png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return ("image/jpeg", "jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return ("image/gif", "gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return ("image/webp", "webp");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return ("image/avif", "avif");
        }
    }
    let path = url
        .split('#')
        .next()
        .unwrap_or(url)
        .split('?')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path.ends_with(".png") {
        ("image/png", "png")
    } else if path.ends_with(".webp") {
        ("image/webp", "webp")
    } else if path.ends_with(".gif") {
        ("image/gif", "gif")
    } else if path.ends_with(".avif") {
        ("image/avif", "avif")
    } else {
        ("image/jpeg", "jpg")
    }
}

fn derive_photo_filename(url: &str, ext: &str) -> String {
    let raw_seg = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path()
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .map(str::to_string)
        })
        .unwrap_or_default();
    let cleaned: String = raw_seg
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        return format!("nostr-photo.{ext}");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".avif")
    {
        trimmed.to_string()
    } else {
        format!("{trimmed}.{ext}")
    }
}

async fn save_photo_source(src: &str, sha256: Option<&str>) -> Result<(), String> {
    let (bytes, mime, filename) = if let Some(rest) = src.strip_prefix("data:") {
        let (header, payload) = rest
            .split_once(',')
            .ok_or_else(|| "Malformed data URI".to_string())?;
        if !header.to_ascii_lowercase().contains(";base64") {
            return Err("Unsupported data URI encoding".to_string());
        }
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .map_err(|e| format!("Failed to decode photo data: {e}"))?;
        let (mime, ext) = detect_photo_mime_and_ext(&bytes, "");
        (bytes, mime.to_string(), format!("nostr-photo.{ext}"))
    } else if src.starts_with("blob:") {
        #[cfg(feature = "web")]
        {
            let client =
                crate::platform::http::http_client().map_err(|e| format!("http client: {e}"))?;
            let resp = client
                .get(src)
                .send()
                .await
                .map_err(|e| format!("Failed to read photo blob: {e}"))?;
            let bytes =
                crate::platform::http::read_response_bytes_bounded(resp, 25 * 1024 * 1024).await?;
            let (mime, ext) = detect_photo_mime_and_ext(&bytes, "");
            (bytes, mime.to_string(), format!("nostr-photo.{ext}"))
        }
        #[cfg(not(feature = "web"))]
        {
            return Err("Blob download is unavailable on this platform".to_string());
        }
    } else {
        let bytes =
            crate::stores::media::blossom_store::download_public_blob_unauthenticated(src, sha256)
                .await?;
        let (mime, ext) = detect_photo_mime_and_ext(&bytes, src);
        let filename = derive_photo_filename(src, ext);
        (bytes, mime.to_string(), filename)
    };
    crate::platform::download::save_bytes(&filename, &bytes, &mime)
}

fn profile_route_target(pubkey_hex: &str) -> String {
    PublicKey::from_hex(pubkey_hex)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| pubkey_hex.to_string())
}

/// Skeleton loader matching the elevated visual moment card geometry (semantic tokens).
#[component]
pub fn PhotoCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden mb-5 animate-pulse",
            div { class: "px-3.5 py-3 flex items-center gap-3",
                div { class: "w-9 h-9 rounded-full bg-muted shrink-0" }
                div { class: "flex-1 space-y-1.5",
                    div { class: "h-3.5 bg-muted rounded-full w-28" }
                    div { class: "h-2.5 bg-muted rounded-full w-20" }
                }
                div { class: "w-7 h-7 rounded-full bg-muted" }
            }
            div { class: "w-full aspect-[4/5] max-h-[540px] bg-muted" }
            div { class: "px-3.5 py-3 flex items-center gap-4",
                div { class: "w-11 h-5 bg-muted rounded-full" }
                div { class: "w-11 h-5 bg-muted rounded-full" }
                div { class: "w-11 h-5 bg-muted rounded-full" }
                div { class: "w-6 h-6 bg-muted rounded-full ml-auto" }
            }
            div { class: "px-3.5 pb-4 space-y-2",
                div { class: "h-4 bg-muted rounded-full w-2/3" }
                div { class: "h-3.5 bg-muted rounded-full w-full" }
                div { class: "h-3.5 bg-muted rounded-full w-4/5" }
            }
        }
    }
}

/// Backwards-compatible NIP-68 `PhotoCard` accepting a raw `Event`.
/// Used across Home, Search, Notifications, Profiles, RichContent embeds, and PhotoViewer.
#[component]
pub fn PhotoCard(
    event: Event,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = false)] is_detail_view: bool,
    #[props(default)] on_open_comments: Option<EventHandler<PhotoPost>>,
    #[props(default)] on_hashtag_click: Option<EventHandler<String>>,
    #[props(default)] on_location_click: Option<EventHandler<(String, Option<String>)>>,
    #[props(default = true)] enable_global_interaction: bool,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = true)] show_report_banner: bool,
) -> Element {
    let Some(post) = PhotoPost::parse_public(&event) else {
        return rsx! {};
    };
    rsx! {
        MomentCard {
            post,
            precomputed_counts,
            is_detail_view,
            on_open_comments,
            on_hashtag_click,
            on_location_click,
            enable_global_interaction,
            show_wot_cue,
            show_report_banner,
        }
    }
}

/// Visual Moment Card rendering both public NIP-68 (`kind 20`)
/// posts and E2E-encrypted Close Friends moments.
#[component]
pub fn MomentCard(
    post: PhotoPost,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = false)] is_detail_view: bool,
    #[props(default)] on_open_comments: Option<EventHandler<PhotoPost>>,
    #[props(default)] on_hashtag_click: Option<EventHandler<String>>,
    #[props(default)] on_location_click: Option<EventHandler<(String, Option<String>)>>,
    #[props(default = true)] enable_global_interaction: bool,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = true)] show_report_banner: bool,
) -> Element {
    if post.images.is_empty() {
        return rsx! {};
    }
    rsx! {
        MomentCardInner {
            post,
            precomputed_counts,
            is_detail_view,
            on_open_comments,
            on_hashtag_click,
            on_location_click,
            enable_global_interaction,
            show_wot_cue,
            show_report_banner,
        }
    }
}

#[component]
fn MomentCardInner(
    post: PhotoPost,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = false)] is_detail_view: bool,
    #[props(default)] on_open_comments: Option<EventHandler<PhotoPost>>,
    #[props(default)] on_hashtag_click: Option<EventHandler<String>>,
    #[props(default)] on_location_click: Option<EventHandler<(String, Option<String>)>>,
    #[props(default = true)] enable_global_interaction: bool,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = true)] show_report_banner: bool,
) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let is_private = post.is_private;
    let event_id = post.id.clone();
    let author_pubkey = post.author.clone();

    // Unconditional content-policy visibility check (blocks/mutes/NIP-09 deletions/NIP-62 vanishes)
    let visibility = use_metadata_visibility(
        event_id.clone(),
        author_pubkey.clone(),
        post.created_at,
        post.caption.clone(),
    );

    let author_metadata = use_author_metadata(author_pubkey.clone());
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let timestamp = format_relative_time_or(post.created_at, "just now");

    // Carousel, swipe, annotations & lightbox state
    let mut current_image_index = use_signal(|| 0usize);
    let mut resolved_private_uris = use_signal(HashMap::<usize, String>::new);
    let mut swipe_origin = use_signal(|| Option::<(f64, f64)>::None);
    let mut swipe_drag_dx = use_signal(|| 0.0f64);
    let mut suppress_next_click = use_signal(|| false);
    let mut show_annotations = use_signal(|| false);
    let mut heart_bloom_tick = use_signal(|| 0u64);
    let mut caption_expanded = use_signal(|| is_detail_view);
    let mut menu_open = use_signal(|| false);

    // Public interaction state
    let reaction = use_reaction(
        event_id.clone(),
        author_pubkey.clone(),
        precomputed_counts.as_ref(),
    );
    let is_bookmarked = !is_private && bookmarks::is_bookmarked(&event_id);
    let mut is_bookmarking = use_signal(|| false);
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let mut is_reposting = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut is_zapped = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let follow = use_follow_action(author_pubkey.clone());

    // Inline comment state
    let mut comment_text = use_signal(String::new);
    let mut is_posting_comment = use_signal(|| false);

    // Private Close Friends interaction state
    let mut sending_private_like = use_signal(|| false);
    let private_interactions = if is_private {
        let _rev = *CLOSE_FRIENDS_REVISION.read();
        CLOSE_FRIENDS_INTERACTIONS
            .resolve()
            .get_tracked(&event_id)
            .unwrap_or_default()
    } else {
        Default::default()
    };
    let our_pk_hex = auth_store::get_pubkey();
    let user_private_liked = is_private
        && our_pk_hex.as_deref().is_some_and(|me| {
            private_interactions
                .reactions
                .iter()
                .any(|r| r.author.eq_ignore_ascii_case(me))
        });

    // Sync public counts from precomputed or global interaction registry
    use_effect(use_reactive(&precomputed_counts, move |counts_opt| {
        if let Some(counts) = counts_opt {
            reply_count.set(counts.replies);
            repost_count.set(counts.reposts);
            zap_amount_sats.set(counts.zap_amount_sats);
            is_reposted.set(counts.user_reposted.unwrap_or(false));
            is_zapped.set(counts.user_zapped.unwrap_or(false));
        }
    }));

    let has_precomputed = precomputed_counts.is_some();
    let eid_counts = event_id.clone();
    use_effect(use_reactive!(|(eid_counts, has_precomputed, is_private)| {
        if has_precomputed || is_private {
            return;
        }
        if let Some(counts) = get_global_interaction(&eid_counts) {
            reply_count.set(counts.replies);
            repost_count.set(counts.reposts);
            zap_amount_sats.set(counts.zap_amount_sats);
            if let Some(v) = counts.user_reposted {
                is_reposted.set(v);
            }
            if let Some(v) = counts.user_zapped {
                is_zapped.set(v);
            }
        }
    }));

    // Inline comment submit (NIP-22 Kind 1111 for public, encrypted Kind 1111 for Close Friends)
    let post_for_comment = post.clone();
    let eid_for_comment = event_id.clone();
    let submit_inline_comment = use_callback(move |_: ()| {
        let text = comment_text.read().trim().to_string();
        if text.is_empty() || *is_posting_comment.peek() || !has_signer {
            return;
        }
        is_posting_comment.set(true);
        let p = post_for_comment.clone();
        let eid = eid_for_comment.clone();
        spawn(async move {
            let outcome = if p.is_private {
                send_private_comment(&p, &text).await.map(|_| ())
            } else if let Some(ref root_ev) = p.event {
                publish_nip22_comment_tracked(root_ev, text, None)
                    .await
                    .map(|_| {
                        let delta = InteractionCounts {
                            replies: 1,
                            ..Default::default()
                        };
                        apply_global_interaction_delta(
                            &eid,
                            &delta,
                            nostr::event::Kind::Comment,
                            None,
                            true,
                            None,
                            false,
                            None,
                        );
                        reply_count.with_mut(|c| *c = c.saturating_add(1));
                    })
            } else {
                Err("Cannot comment on this photo".to_string())
            };
            match outcome {
                Ok(()) => {
                    comment_text.set(String::new());
                }
                Err(err) => {
                    // Draft preserved on error!
                    toast.error(format!("Comment failed: {err}"), ToastOptions::new());
                }
            }
            is_posting_comment.set(false);
        });
    });

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let image_count = post.images.len();
    let current_idx = (*current_image_index.read()).min(image_count.saturating_sub(1));
    let current_img = &post.images[current_idx];
    let frame_aspect = clamped_aspect(post.images.first().and_then(|i| i.dim));

    // Lightbox opener (single tap on photo)
    let images_for_lb = post.images.clone();
    let author_for_lb = author_pubkey.clone();
    let open_photo_lightbox = move |e: MouseEvent| {
        e.stop_propagation();
        if *suppress_next_click.peek() {
            suppress_next_click.set(false);
            return;
        }
        let idx = (*current_image_index.peek()).min(images_for_lb.len().saturating_sub(1));
        let resolved_map = resolved_private_uris.peek();
        let lb_images: Vec<LightboxImage> = images_for_lb
            .iter()
            .enumerate()
            .filter_map(|(i, img)| {
                if img.encryption.is_some() {
                    let uri = resolved_map.get(&i)?.clone();
                    Some(LightboxImage::simple(uri, img.alt.clone()))
                } else {
                    Some(LightboxImage {
                        url: img.url.clone(),
                        alt: img.alt.clone(),
                        dim: img.dim,
                        blurhash: img.blurhash.clone(),
                        thumbhash: img.thumbhash.clone(),
                        fallbacks: img.fallbacks.clone(),
                        sha256: img.sha256.clone(),
                        author_pubkey: Some(author_for_lb.clone()),
                    })
                }
            })
            .collect();
        if !lb_images.is_empty() {
            let clamped = idx.min(lb_images.len().saturating_sub(1));
            open_lightbox(lb_images, clamped);
        }
    };

    // Double-tap to like + spring heart bloom
    let reaction_for_dbl = reaction.clone();
    let eid_for_dbl = event_id.clone();
    let author_for_dbl = author_pubkey.clone();
    let recipients_for_dbl = post.recipients.clone();
    let handle_double_tap = move |e: MouseEvent| {
        e.stop_propagation();
        heart_bloom_tick.with_mut(|t| *t = t.wrapping_add(1));
        let tick_now = *heart_bloom_tick.peek();
        spawn(async move {
            crate::platform::timer::sleep_ms(850).await;
            if *heart_bloom_tick.peek() == tick_now {
                heart_bloom_tick.set(0);
            }
        });
        if !has_signer {
            return;
        }
        if is_private {
            if !user_private_liked && !*sending_private_like.peek() {
                sending_private_like.set(true);
                let tid = eid_for_dbl.clone();
                let taut = author_for_dbl.clone();
                let recs = recipients_for_dbl.clone();
                spawn(async move {
                    if let Err(err) =
                        send_private_reaction(&tid, &taut, KIND_PICTURE, &recs, "❤️").await
                    {
                        toast.error(format!("Like failed: {err}"), ToastOptions::new());
                    }
                    sending_private_like.set(false);
                });
            }
        } else if !*reaction_for_dbl.is_liked.peek() {
            reaction_for_dbl.toggle_like.call(());
        }
    };

    // Show title only when non-empty and not redundant with the beginning of caption
    let visible_title = post.title.as_ref().filter(|t| {
        let t_clean = t.trim();
        !t_clean.is_empty() && !post.caption.starts_with(t_clean)
    });

    let caption_is_long = post.caption.chars().count() > 170 || post.caption.lines().count() > 3;
    let is_expanded = *caption_expanded.read();

    let card_border_class = if is_private {
        "rounded-2xl bg-card border border-emerald-500/35 ring-1 ring-emerald-500/10 shadow-xs overflow-hidden transition-shadow hover:shadow-sm"
    } else {
        "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden transition-shadow hover:shadow-sm"
    };

    let detail_id_card = event_id.clone();
    let detail_id_menu = event_id.clone();
    let detail_id_comment = event_id.clone();
    let post_for_sheet = post.clone();
    let post_for_sheet_priv = post.clone();
    let eid_repost = event_id.clone();
    let eid_bookmark = event_id.clone();
    let first_public_url = (!is_private).then(|| current_img.url.clone());
    let current_img_sha = current_img.sha256.clone();
    let share_title_val = post
        .title
        .clone()
        .unwrap_or_else(|| format!("Photo by {display_name}"));
    let share_text_val = {
        let cap = post.caption.trim();
        if !cap.is_empty() {
            cap.lines().next().unwrap_or(cap).chars().take(120).collect()
        } else {
            share_title_val.clone()
        }
    };

    let subtitle_el = rsx! {
        div { class: "flex items-center flex-wrap gap-x-1.5 gap-y-0.5 text-xs text-muted-foreground mt-0.5",
            span { "{timestamp}" }
            if let Some(loc) = post.location.clone() {
                span { "·" }
                {
                    let loc_click = loc.clone();
                    let gh_click = post.geohash.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-0.5 text-muted-foreground hover:text-foreground transition truncate max-w-[180px] cursor-pointer",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                if let Some(cb) = on_location_click {
                                    cb.call((loc_click.clone(), gh_click.clone()));
                                }
                            },
                            MapPinIcon { class: "w-3 h-3 shrink-0".to_string() }
                            span { class: "truncate", "{loc}" }
                        }
                    }
                }
            }
            if is_private {
                span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                    StarFilledIcon { class: "w-2.5 h-2.5".to_string() }
                    "Close Friends"
                }
            }
        }
    };

    let has_lightning = !is_private
        && author_metadata
            .read()
            .as_ref()
            .and_then(|m| m.lud16.as_ref().or(m.lud06.as_ref()))
            .is_some();

    let bech32_nevent = post.event.as_ref().and_then(|ev| {
        nostr::nips::nip19::Nip19Event::new(ev.id)
            .author(ev.pubkey)
            .to_bech32()
            .ok()
    });

    rsx! {
        article {
            class: "{card_border_class}",
            "data-card-root": "",
            onclick: move |_| {
                if !is_detail_view && !is_private {
                    nav.push(Route::PhotoDetail {
                        photo_id: detail_id_card.clone(),
                    });
                }
            },

            if enable_global_interaction && !has_precomputed && !is_private {
                UseGlobalInteraction { event_id: event_id.clone() }
            }

            // Header
            div { class: "px-3.5 py-3",
                AuthorHeader {
                    pubkey: author_pubkey.clone(),
                    name: display_name.clone(),
                    picture: author_picture,
                    avatar_class: "w-9 h-9 rounded-full".to_string(),
                    name_class: "font-semibold text-sm text-foreground hover:underline block truncate".to_string(),
                    badge: if show_wot_cue && !is_private {
                        Some(rsx! { WotAuthorCue { author_pubkey: author_pubkey.clone() } })
                    } else {
                        None
                    },
                    subtitle: Some(subtitle_el),
                    div { class: "relative shrink-0",
                        ActionMenuTrigger {
                            label: "Photo actions".to_string(),
                            is_open: menu_open,
                        }
                        if *menu_open.read() {
                            ActionMenuPanel {
                                label: "Photo actions".to_string(),
                                is_open: menu_open,
                                if !is_private {
                                    FollowMenuItem {
                                        follow,
                                        who: "author",
                                        is_open: menu_open,
                                    }
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: "{MENU_ITEM_CLASS} text-sm",
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            menu_open.set(false);
                                            nav.push(Route::PhotoDetail {
                                                photo_id: detail_id_menu.clone(),
                                            });
                                        },
                                        ExternalLinkIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        "Open full view"
                                    }
                                    if let Some(nevent) = bech32_nevent.clone() {
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "{MENU_ITEM_CLASS} text-sm",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                menu_open.set(false);
                                                let share_url = format!("https://nostr.blue/photos/{nevent}");
                                                spawn(async move {
                                                    match crate::platform::clipboard::copy_to_clipboard(&share_url).await {
                                                        Ok(()) => toast.success("Link copied".to_string(), ToastOptions::new()),
                                                        Err(_) => toast.error("Failed to copy link".to_string(), ToastOptions::new()),
                                                    }
                                                });
                                            },
                                            CopyIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            "Copy link"
                                        }
                                    }
                                    if let Some(img_url) = first_public_url.clone() {
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "{MENU_ITEM_CLASS} text-sm",
                                            onclick: {
                                                let save_url = img_url.clone();
                                                let save_sha = current_img_sha.clone();
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    menu_open.set(false);
                                                    let url = save_url.clone();
                                                    let sha = save_sha.clone();
                                                    spawn(async move {
                                                        match save_photo_source(&url, sha.as_deref()).await {
                                                            Ok(()) => toast.success(
                                                                "Photo saved".to_string(),
                                                                ToastOptions::new(),
                                                            ),
                                                            Err(err) => toast.error(
                                                                format!("Save failed: {err}"),
                                                                ToastOptions::new(),
                                                            ),
                                                        }
                                                    });
                                                }
                                            },
                                            DownloadIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            "Save photo"
                                        }
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "{MENU_ITEM_CLASS} text-sm",
                                            onclick: {
                                                let share_url = bech32_nevent
                                                    .as_ref()
                                                    .map(|n| format!("https://nostr.blue/photos/{n}"))
                                                    .unwrap_or_else(|| img_url.clone());
                                                let s_title = share_title_val.clone();
                                                let s_text = share_text_val.clone();
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    menu_open.set(false);
                                                    let url = share_url.clone();
                                                    let t = s_title.clone();
                                                    let body = s_text.clone();
                                                    spawn(async move {
                                                        match crate::platform::external_nav::share(&t, &body, &url).await {
                                                            Ok(()) => {}
                                                            Err(_) => {
                                                                match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                                                    Ok(()) => toast.success(
                                                                        "Share link copied".to_string(),
                                                                        ToastOptions::new(),
                                                                    ),
                                                                    Err(_) => toast.error(
                                                                        "Unable to share photo".to_string(),
                                                                        ToastOptions::new(),
                                                                    ),
                                                                }
                                                            }
                                                        }
                                                    });
                                                }
                                            },
                                            ShareIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            "Share photo"
                                        }
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "{MENU_ITEM_CLASS} text-sm",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                menu_open.set(false);
                                                let value = img_url.clone();
                                                spawn(async move {
                                                    match crate::platform::clipboard::copy_to_clipboard(&value).await {
                                                        Ok(()) => toast.success("Image URL copied".to_string(), ToastOptions::new()),
                                                        Err(_) => toast.error("Failed to copy URL".to_string(), ToastOptions::new()),
                                                    }
                                                });
                                            },
                                            CopyIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                            "Copy image URL"
                                        }
                                    }
                                    if has_signer
                                        && !our_pk_hex
                                            .as_deref()
                                            .is_some_and(|me| me.eq_ignore_ascii_case(&author_pubkey))
                                    {
                                        div { class: "my-1 border-t border-border/70" }
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "{MENU_ITEM_CLASS} text-sm text-muted-foreground",
                                            onclick: {
                                                let pk_block = author_pubkey.clone();
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    menu_open.set(false);
                                                    let pk = pk_block.clone();
                                                    spawn(async move {
                                                        match crate::stores::nostr_client::block_user(pk).await {
                                                            Ok(()) => toast.success("User blocked".to_string(), ToastOptions::new()),
                                                            Err(err) => toast.error(format!("Block failed: {err}"), ToastOptions::new()),
                                                        }
                                                    });
                                                }
                                            },
                                            XCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            "Block author"
                                        }
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: "{MENU_ITEM_CLASS} text-sm text-destructive",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                menu_open.set(false);
                                                show_report_modal.set(true);
                                            },
                                            FlagIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            "Report photo"
                                        }
                                    }
                                } else {
                                    div { class: "px-4 py-2.5 text-xs text-muted-foreground flex items-center gap-2",
                                        LockIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                        span { "End-to-end encrypted moment" }
                                    }
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: "{MENU_ITEM_CLASS} text-sm",
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            menu_open.set(false);
                                            let idx = (*current_image_index.peek())
                                                .min(image_count.saturating_sub(1));
                                            let resolved_opt =
                                                resolved_private_uris.peek().get(&idx).cloned();
                                            let Some(uri) = resolved_opt else {
                                                toast.info(
                                                    "Wait for photo to finish decrypting".to_string(),
                                                    ToastOptions::new(),
                                                );
                                                return;
                                            };
                                            spawn(async move {
                                                match save_photo_source(&uri, None).await {
                                                    Ok(()) => toast.success(
                                                        "Photo saved".to_string(),
                                                        ToastOptions::new(),
                                                    ),
                                                    Err(err) => toast.error(
                                                        format!("Save failed: {err}"),
                                                        ToastOptions::new(),
                                                    ),
                                                }
                                            });
                                        },
                                        DownloadIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        "Save photo"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if show_report_banner && !is_private {
                div { class: "px-3.5 empty:hidden",
                    NoteFollowReportBanner { event_id: event_id.clone() }
                }
            }

            // Single SensitiveGuard wrapping media + editorial story footer together
            SensitiveGuard {
                reason: post.content_warning.clone(),
                div {
                    // Full-bleed Media Stage (aspect-locked to slide 0 clamped [0.8, 1.91] + PointerEvent swipe)
                    div {
                        class: "relative w-full bg-muted/40 overflow-hidden select-none cursor-zoom-in group touch-pan-y",
                        style: "aspect-ratio: {frame_aspect:.4}; max-height: 78vh;",
                        onclick: open_photo_lightbox,
                        ondoubleclick: handle_double_tap,
                        onpointerdown: move |evt: PointerEvent| {
                            if image_count <= 1 {
                                return;
                            }
                            let c = evt.client_coordinates();
                            swipe_origin.set(Some((c.x, c.y)));
                            swipe_drag_dx.set(0.0);
                        },
                        onpointermove: move |evt: PointerEvent| {
                            if image_count <= 1 {
                                return;
                            }
                            let Some((sx, sy)) = *swipe_origin.peek() else {
                                return;
                            };
                            let c = evt.client_coordinates();
                            let dx = c.x - sx;
                            let dy = c.y - sy;
                            if dx.abs() > 8.0 && dx.abs() > dy.abs() {
                                let idx = *current_image_index.peek();
                                let at_edge =
                                    (idx == 0 && dx > 0.0) || (idx + 1 >= image_count && dx < 0.0);
                                let damped = if at_edge { dx * 0.25 } else { dx };
                                swipe_drag_dx.set(damped.clamp(-96.0, 96.0));
                            }
                        },
                        onpointerup: move |evt: PointerEvent| {
                            if image_count <= 1 {
                                return;
                            }
                            let Some((sx, sy)) = *swipe_origin.peek() else {
                                return;
                            };
                            let c = evt.client_coordinates();
                            let dx = c.x - sx;
                            let dy = c.y - sy;
                            swipe_origin.set(None);
                            swipe_drag_dx.set(0.0);
                            if dx.abs() >= 44.0 && dx.abs() > dy.abs() * 1.2 {
                                suppress_next_click.set(true);
                                show_annotations.set(false);
                                if dx < 0.0 {
                                    current_image_index.with_mut(|i| {
                                        if *i + 1 < image_count {
                                            *i += 1;
                                        }
                                    });
                                } else {
                                    current_image_index.with_mut(|i| *i = i.saturating_sub(1));
                                }
                            }
                        },
                        onpointercancel: move |_| {
                            swipe_origin.set(None);
                            swipe_drag_dx.set(0.0);
                        },

                        {
                            let drag_dx = *swipe_drag_dx.read();
                            let slide_wrapper_class = if drag_dx.abs() > 0.1 {
                                "w-full h-full"
                            } else {
                                "w-full h-full transition-transform duration-150 ease-out"
                            };
                            rsx! {
                                div {
                                    class: "{slide_wrapper_class}",
                                    style: "transform: translateX({drag_dx:.1}px);",
                                    draggable: "false",
                                    if let Some(enc) = current_img.encryption.clone() {
                                        for enc in std::iter::once(enc) {
                                            EncryptedMediaImage {
                                                key: "{post.id}-{current_idx}",
                                                url: current_img.url.clone(),
                                                mime: current_img.mime.clone(),
                                                encryption: enc,
                                                sha256: current_img.sha256.clone(),
                                                plain_sha256: current_img.plain_sha256.clone(),
                                                alt: current_img.alt.clone().unwrap_or_else(|| "Private photo".to_string()),
                                                dim: current_img.dim,
                                                blurhash: current_img.blurhash.clone(),
                                                thumbhash: current_img.thumbhash.clone(),
                                                container_class: "w-full h-full".to_string(),
                                                class: "w-full h-full object-cover".to_string(),
                                                reserve_aspect: false,
                                                on_resolved: move |uri: String| {
                                                    resolved_private_uris.write().insert(current_idx, uri);
                                                },
                                            }
                                        }
                                    } else {
                                        for _ in std::iter::once(()) {
                                            ResilientImage {
                                                key: "{post.id}-{current_idx}",
                                                url: current_img.url.clone(),
                                                alt: current_img.alt.clone().unwrap_or_else(|| {
                                                    post.title.clone().unwrap_or_else(|| "Photo".to_string())
                                                }),
                                                dim: current_img.dim,
                                                blurhash: current_img.blurhash.clone(),
                                                thumbhash: current_img.thumbhash.clone(),
                                                fallbacks: current_img.fallbacks.clone(),
                                                sha256: current_img.sha256.clone(),
                                                author_pubkey: Some(author_pubkey.clone()),
                                                container_class: "w-full h-full".to_string(),
                                                class: "w-full h-full object-cover".to_string(),
                                                reserve_aspect: false,
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // NIP-68 `annotate-user` interactive person-tag pins (revealed on hover or tap)
                        if !current_img.annotations.is_empty() {
                            {
                                let pins_visible = *show_annotations.read();
                                let ann_count = current_img.annotations.len();
                                rsx! {
                                    for (pin_idx, ann) in current_img.annotations.iter().enumerate() {
                                        {
                                            let label = profiles::get_profile(&ann.pubkey)
                                                .and_then(|p| p.display_name.or(p.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| truncate_pubkey(&ann.pubkey));
                                            let profile_target = profile_route_target(&ann.pubkey);
                                            let tx = if ann.x < 0.16 {
                                                "0%"
                                            } else if ann.x > 0.84 {
                                                "-100%"
                                            } else {
                                                "-50%"
                                            };
                                            let ty = if ann.y < 0.18 {
                                                "6px"
                                            } else {
                                                "calc(-100% - 6px)"
                                            };
                                            let pin_pos_style = format!(
                                                "left: {:.2}%; top: {:.2}%;",
                                                ann.x * 100.0,
                                                ann.y * 100.0,
                                            );
                                            let pin_visibility = if pins_visible {
                                                "opacity-100 pointer-events-auto scale-100"
                                            } else {
                                                "opacity-0 group-hover:opacity-100 pointer-events-none group-hover:pointer-events-auto scale-95 group-hover:scale-100"
                                            };
                                            rsx! {
                                                div {
                                                    key: "pin-{current_idx}-{pin_idx}-{ann.pubkey}",
                                                    class: "absolute z-20 transition-all duration-150 {pin_visibility}",
                                                    style: "{pin_pos_style}",
                                                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                                    // Exact anchor dot at (x, y)
                                                    span { class: "block w-2.5 h-2.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white ring-2 ring-black/60 shadow-sm pointer-events-none" }
                                                    button {
                                                        r#type: "button",
                                                        class: "absolute left-0 top-0 inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-black/80 hover:bg-black text-white text-xs font-medium whitespace-nowrap backdrop-blur-md shadow-lg border border-white/15 cursor-pointer transition",
                                                        style: "transform: translate({tx}, {ty});",
                                                        aria_label: "View tagged profile {label}",
                                                        onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                                        onclick: move |e: MouseEvent| {
                                                            e.stop_propagation();
                                                            nav.push(Route::Profile {
                                                                pubkey: profile_target.clone(),
                                                            });
                                                        },
                                                        UserIcon { class: "w-3 h-3 text-white/80 shrink-0".to_string() }
                                                        "@{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: if pins_visible { "Hide tagged people" } else { "Show tagged people" },
                                        aria_pressed: pins_visible,
                                        title: "Tagged people",
                                        class: if pins_visible {
                                            "absolute bottom-3 left-3 z-20 inline-flex items-center gap-1 px-2 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold shadow-md cursor-pointer transition"
                                        } else {
                                            "absolute bottom-3 left-3 z-20 inline-flex items-center gap-1 px-2 py-1 rounded-full bg-black/60 hover:bg-black/80 text-white text-xs font-medium backdrop-blur-md cursor-pointer transition"
                                        },
                                        onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            show_annotations.with_mut(|v| *v = !*v);
                                        },
                                        UserIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { class: "tabular-nums", "{ann_count}" }
                                    }
                                }
                            }
                        }

                        // Double-tap heart bloom animation
                        if *heart_bloom_tick.read() > 0 {
                            for tick in std::iter::once(*heart_bloom_tick.read()) {
                                div {
                                    key: "bloom-{tick}",
                                    class: "absolute inset-0 flex items-center justify-center pointer-events-none z-20",
                                    div { class: "nb-heart-bloom drop-shadow-lg text-white",
                                        HeartIcon {
                                            class: "w-20 h-20 text-rose-500 drop-shadow-[0_6px_18px_rgba(0,0,0,0.45)]".to_string(),
                                            filled: true,
                                        }
                                    }
                                }
                            }
                        }

                        // Multi-photo carousel controls (all stop propagation!)
                        if image_count > 1 {
                            // Top-right frosted counter pill
                            div { class: "absolute top-3 right-3 px-2.5 py-0.5 rounded-full bg-black/55 backdrop-blur-md text-white text-xs font-medium tabular-nums pointer-events-none z-10",
                                "{current_idx + 1} / {image_count}"
                            }
                            if current_idx > 0 {
                                button {
                                    r#type: "button",
                                    class: "absolute left-2.5 top-1/2 -translate-y-1/2 w-8 h-8 rounded-full bg-black/45 hover:bg-black/65 backdrop-blur-md text-white flex items-center justify-center transition opacity-90 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 z-10 cursor-pointer",
                                    aria_label: "Previous photo",
                                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_annotations.set(false);
                                        current_image_index.with_mut(|i| *i = i.saturating_sub(1));
                                    },
                                    ChevronLeftAltIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            if current_idx + 1 < image_count {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 w-8 h-8 rounded-full bg-black/45 hover:bg-black/65 backdrop-blur-md text-white flex items-center justify-center transition opacity-90 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 z-10 cursor-pointer",
                                    aria_label: "Next photo",
                                    onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_annotations.set(false);
                                        current_image_index.with_mut(|i| {
                                            if *i + 1 < image_count {
                                                *i += 1;
                                            }
                                        });
                                    },
                                    ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            // Bottom pagination pills
                            div {
                                class: "absolute bottom-3 left-1/2 -translate-x-1/2 flex items-center gap-1.5 px-2 py-1 rounded-full bg-black/35 backdrop-blur-sm z-10",
                                onpointerdown: move |e: PointerEvent| e.stop_propagation(),
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                for idx in 0..image_count {
                                    button {
                                        key: "{idx}",
                                        r#type: "button",
                                        aria_label: "Photo {idx + 1}",
                                        class: if idx == current_idx {
                                            "h-1.5 w-4 rounded-full bg-white transition-all cursor-pointer"
                                        } else {
                                            "h-1.5 w-1.5 rounded-full bg-white/55 hover:bg-white/80 transition-all cursor-pointer"
                                        },
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            show_annotations.set(false);
                                            current_image_index.set(idx);
                                        },
                                    }
                                }
                            }
                        }
                    }

                    // Action Bar
                    if is_private {
                        div { class: "px-3.5 pt-2.5 pb-1.5 flex items-center gap-3",
                            button {
                                r#type: "button",
                                disabled: !has_signer || *sending_private_like.read(),
                                class: if user_private_liked {
                                    "inline-flex items-center gap-1.5 text-rose-500 transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 text-foreground/80 hover:text-rose-500 transition cursor-pointer"
                                },
                                onclick: {
                                    let tid = event_id.clone();
                                    let taut = author_pubkey.clone();
                                    let recs = post.recipients.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        if !has_signer || *sending_private_like.peek() {
                                            return;
                                        }
                                        sending_private_like.set(true);
                                        let tid = tid.clone();
                                        let taut = taut.clone();
                                        let recs = recs.clone();
                                        spawn(async move {
                                            if let Err(err) =
                                                send_private_reaction(&tid, &taut, KIND_PICTURE, &recs, "❤️").await
                                            {
                                                toast.error(format!("Like failed: {err}"), ToastOptions::new());
                                            }
                                            sending_private_like.set(false);
                                        });
                                    }
                                },
                                HeartIcon {
                                    class: "w-5 h-5".to_string(),
                                    filled: user_private_liked,
                                }
                                if !private_interactions.reactions.is_empty() {
                                    span { class: "text-sm font-medium tabular-nums",
                                        "{private_interactions.reactions.len()}"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 text-foreground/80 hover:text-emerald-600 dark:hover:text-emerald-400 transition cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    if let Some(cb) = on_open_comments {
                                        cb.call(post_for_sheet_priv.clone());
                                    }
                                },
                                MessageCircleIcon { class: "w-5 h-5".to_string(), filled: false }
                                if !private_interactions.comments.is_empty() {
                                    span { class: "text-sm font-medium tabular-nums",
                                        "{private_interactions.comments.len()}"
                                    }
                                }
                            }
                            span { class: "ml-auto inline-flex items-center gap-1 text-[11px] text-emerald-700 dark:text-emerald-400 bg-emerald-500/10 px-2 py-0.5 rounded-full",
                                LockIcon { class: "w-3 h-3".to_string() }
                                "Encrypted"
                            }
                        }
                    } else {
                        div { class: "px-3.5 pt-2.5 pb-1.5 flex items-center gap-3.5",
                            ReactionButton {
                                reaction: reaction.clone(),
                                has_signer,
                                icon_class: "w-5 h-5".to_string(),
                                count_class: "text-sm tabular-nums".to_string(),
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 text-foreground/80 hover:text-primary transition cursor-pointer",
                                aria_label: "Comments",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    if let Some(cb) = on_open_comments {
                                        cb.call(post_for_sheet.clone());
                                    } else {
                                        nav.push(Route::PhotoDetail {
                                            photo_id: detail_id_comment.clone(),
                                        });
                                    }
                                },
                                MessageCircleIcon { class: "w-5 h-5".to_string(), filled: false }
                                if *reply_count.read() > 0 {
                                    span { class: "text-sm tabular-nums", "{reply_count}" }
                                }
                            }
                            {
                                let is_protected = post.event.as_ref().is_some_and(|ev| ev.is_protected());
                                rsx! {
                            button {
                                r#type: "button",
                                class: if *is_reposted.read() {
                                    "inline-flex items-center gap-1.5 text-emerald-500 transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
                                } else {
                                    "inline-flex items-center gap-1.5 text-foreground/80 hover:text-emerald-500 transition cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
                                },
                                disabled: !has_signer || *is_reposting.read() || is_protected,
                                title: if is_protected { "Protected photo (NIP-70) cannot be reposted" } else { "Repost photo" },
                                aria_label: "Repost photo",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    if !has_signer || *is_reposting.peek() || is_protected {
                                        return;
                                    }
                                    let eid = eid_repost.clone();
                                    is_reposting.set(true);
                                    spawn(async move {
                                        match publish_repost(eid.clone(), None).await {
                                            Ok(repost_id) => {
                                                is_reposted.set(true);
                                                repost_count.with_mut(|c| *c = c.saturating_add(1));
                                                let delta = InteractionCounts {
                                                    reposts: 1,
                                                    ..Default::default()
                                                };
                                                apply_global_interaction_delta(
                                                    &eid,
                                                    &delta,
                                                    nostr::event::Kind::GenericRepost,
                                                    None,
                                                    true,
                                                    Some(&repost_id),
                                                    false,
                                                    None,
                                                );
                                            }
                                            Err(err) => {
                                                toast.error(format!("Repost failed: {err}"), ToastOptions::new());
                                            }
                                        }
                                        is_reposting.set(false);
                                    });
                                },
                                Repeat2Icon { class: "w-5 h-5".to_string(), filled: false }
                                if *repost_count.read() > 0 {
                                    span { class: "text-sm tabular-nums",
                                        {
                                            let count = *repost_count.read();
                                            if count > 500 { "500+".to_string() } else { count.to_string() }
                                        }
                                    }
                                }
                            }
                                }
                            }
                            {
                                let photo_zap_splits = post
                                    .event
                                    .as_ref()
                                    .map(|ev| nostrblue_protocol::zap_splits::parse_zap_splits(ev.tags.as_slice()))
                                    .unwrap_or_default();
                                let has_photo_split_recipients = post
                                    .event
                                    .as_ref()
                                    .is_some_and(|ev| {
                                        !nostrblue_protocol::zap_splits::parse_zap_split_recipients(ev.tags.as_slice())
                                            .is_empty()
                                    });
                                let can_zap_photo = has_lightning
                                    || !photo_zap_splits.is_empty()
                                    || has_photo_split_recipients
                                    || *zap_amount_sats.read() > 0;
                                if can_zap_photo {
                                    let lud16 = author_metadata.read().as_ref().and_then(|m| m.lud16.clone());
                                    let lud06 = author_metadata.read().as_ref().and_then(|m| m.lud06.clone());
                                    let zap_btn_cls = if *is_zapped.read() {
                                        "inline-flex items-center gap-1 text-amber-500 transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 text-foreground/80 hover:text-amber-500 transition cursor-pointer"
                                    };
                                    rsx! {
                                        QuickZapButton {
                                            recipient_pubkey: author_pubkey.clone(),
                                            recipient_name: display_name.clone(),
                                            lud16,
                                            lud06,
                                            event_id: Some(event_id.clone()),
                                            target_kind: Some(KIND_PICTURE),
                                            zap_splits: photo_zap_splits,
                                            zap_amount_sats: *zap_amount_sats.read(),
                                            is_zapped: *is_zapped.read(),
                                            button_class: zap_btn_cls.to_string(),
                                            icon_class: "w-5 h-5".to_string(),
                                            count_class: "text-sm tabular-nums".to_string(),
                                            aria_label: "Zap photo".to_string(),
                                            on_open_modal: move |_| show_zap_modal.set(true),
                                            on_quick_zap_success: move |sats: u64| {
                                                is_zapped.set(true);
                                                let next = zap_amount_sats.peek().saturating_add(sats);
                                                zap_amount_sats.set(next);
                                            },
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                            div { class: "ml-auto flex items-center gap-2",
                                PinSaveButton {
                                    content_type: crate::stores::pin_boards_store::PinContentType::Image,
                                    reference: crate::stores::pin_boards_store::PinReference::Event {
                                        id: event_id.clone(),
                                        relay_hint: None,
                                    },
                                    title: post.title.clone().or_else(|| {
                                        let c = post.caption.trim();
                                        (!c.is_empty()).then(|| crate::utils::format::safe_slice(c, 80).to_string())
                                    }),
                                    image: first_public_url.clone(),
                                    domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Moodboard),
                                    label: Some("Save to Moodboard".to_string()),
                                    icon_only: true,
                                }
                                button {
                                    r#type: "button",
                                    class: if is_bookmarked {
                                        "inline-flex items-center gap-1 text-primary transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 text-foreground/80 hover:text-primary transition cursor-pointer"
                                    },
                                    disabled: !has_signer || *is_bookmarking.read(),
                                    aria_label: if is_bookmarked { "Remove bookmark" } else { "Bookmark photo" },
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        if !has_signer || *is_bookmarking.peek() {
                                            return;
                                        }
                                        let eid = eid_bookmark.clone();
                                        is_bookmarking.set(true);
                                        spawn(async move {
                                            let res = if bookmarks::is_bookmarked(&eid) {
                                                bookmarks::unbookmark_event(eid).await
                                            } else {
                                                bookmarks::bookmark_event(eid).await
                                            };
                                            if let Err(err) = res {
                                                toast.error(format!("Bookmark failed: {err}"), ToastOptions::new());
                                            }
                                            is_bookmarking.set(false);
                                        });
                                    },
                                    BookmarkIcon { class: "w-5 h-5".to_string(), filled: is_bookmarked }
                                }
                            }
                        }
                    }

                    // Editorial Story Footer (title, RichContent caption, tagged people, #hashtags)
                    div { class: "px-3.5 pb-3.5 space-y-2",
                        if let Some(t) = visible_title {
                            h3 { class: "font-semibold text-[15px] leading-snug text-foreground break-words",
                                "{t}"
                            }
                        }
                        if !post.caption.is_empty() {
                            div {
                                class: "text-sm leading-relaxed text-foreground/90 break-words",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                div {
                                    class: if !is_expanded && caption_is_long {
                                        "line-clamp-3"
                                    } else {
                                        ""
                                    },
                                    RichContent {
                                        content: post.caption.clone(),
                                        tags: post.tags.clone(),
                                        interactive_media: false,
                                        author_pubkey: Some(author_pubkey.clone()),
                                    }
                                }
                                if caption_is_long && !is_expanded {
                                    button {
                                        r#type: "button",
                                        class: "text-xs font-medium text-muted-foreground hover:text-foreground mt-0.5 cursor-pointer",
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            caption_expanded.set(true);
                                        },
                                        "more"
                                    }
                                }
                            }
                        }

                        // "with @Alice, @Bob" ambient people tag strip
                        if !post.tagged_pubkeys.is_empty() {
                            div {
                                class: "flex items-center flex-wrap gap-x-1.5 gap-y-0.5 text-xs text-muted-foreground",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                span { "with" }
                                for (idx, pk) in post.tagged_pubkeys.iter().take(4).enumerate() {
                                    {
                                        let label = profiles::get_profile(pk)
                                            .and_then(|p| p.display_name.or(p.name))
                                            .filter(|s| !s.trim().is_empty())
                                            .unwrap_or_else(|| truncate_pubkey(pk));
                                        let target = pk.clone();
                                        let suffix = if idx + 1 < post.tagged_pubkeys.len().min(4) { "," } else { "" };
                                        rsx! {
                                            button {
                                                key: "{pk}",
                                                r#type: "button",
                                                class: "font-medium text-foreground/80 hover:underline cursor-pointer",
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    nav.push(Route::Profile { pubkey: target.clone() });
                                                },
                                                "@{label}{suffix}"
                                            }
                                        }
                                    }
                                }
                                if post.tagged_pubkeys.len() > 4 {
                                    span { "+{post.tagged_pubkeys.len() - 4} more" }
                                }
                            }
                        }

                        // Subtle #hashtag chips
                        if !post.hashtags.is_empty() {
                            div {
                                class: "flex items-center flex-wrap gap-1.5 pt-0.5",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                for tag in post.hashtags.iter().take(5) {
                                    {
                                        let t_click = tag.clone();
                                        rsx! {
                                            button {
                                                key: "{tag}",
                                                r#type: "button",
                                                class: "text-xs px-2 py-0.5 rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    if let Some(cb) = on_hashtag_click {
                                                        cb.call(t_click.clone());
                                                    } else {
                                                        nav.push(Route::Search {
                                                            q: format!("#{t_click}"),
                                                        });
                                                    }
                                                },
                                                "#{tag}"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Inline quick NIP-22 comment bar (draft-preserving!)
                        if has_signer && !is_detail_view {
                            div {
                                class: "flex items-center gap-2 pt-2 border-t border-border/50",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                input {
                                    r#type: "text",
                                    placeholder: if is_private {
                                        "Add a private reply..."
                                    } else {
                                        "Add a comment..."
                                    },
                                    value: "{comment_text}",
                                    disabled: *is_posting_comment.read(),
                                    class: "flex-1 text-sm bg-transparent focus:outline-hidden placeholder:text-muted-foreground/70 min-w-0",
                                    oninput: move |e| comment_text.set(e.value()),
                                    onkeydown: move |e| {
                                        if e.key() == Key::Enter && !e.modifiers().shift() {
                                            e.prevent_default();
                                            submit_inline_comment.call(());
                                        }
                                    },
                                }
                                if !comment_text.read().trim().is_empty() {
                                    button {
                                        r#type: "button",
                                        disabled: *is_posting_comment.read(),
                                        class: if is_private {
                                            "inline-flex items-center gap-1 text-xs font-semibold text-emerald-600 dark:text-emerald-400 hover:opacity-80 disabled:opacity-50 cursor-pointer shrink-0"
                                        } else {
                                            "inline-flex items-center gap-1 text-xs font-semibold text-primary hover:opacity-80 disabled:opacity-50 cursor-pointer shrink-0"
                                        },
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            submit_inline_comment.call(());
                                        },
                                        if *is_posting_comment.read() {
                                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                        } else {
                                            SendIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                        "Post"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if *show_zap_modal.read()
            && !is_private
            && let Some(ref ev) = post.event
        {
            ZapModal {
                recipient_pubkey: author_pubkey.clone(),
                recipient_name: display_name.clone(),
                lud16: author_metadata.read().as_ref().and_then(|m| m.lud16.clone()),
                lud06: author_metadata.read().as_ref().and_then(|m| m.lud06.clone()),
                event_id: Some(event_id.clone()),
                target_kind: Some(KIND_PICTURE),
                zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(ev.tags.as_slice()),
                zap_split_recipients: nostrblue_protocol::zap_splits::parse_zap_split_recipients(ev.tags.as_slice()),
                zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(
                    ev.tags.as_slice(),
                ),
                on_close: move |_| show_zap_modal.set(false),
            }
        }

        if *show_report_modal.read() && !is_private {
            ReportModal {
                event_id: event_id.clone(),
                author_pubkey: author_pubkey.clone(),
                blob_hashes: post
                    .images
                    .iter()
                    .filter_map(|img| img.sha256.clone())
                    .collect(),
                on_close: move |_| show_report_modal.set(false),
            }
        }
    }
}
