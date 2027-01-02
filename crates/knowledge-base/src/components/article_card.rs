use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, ClockIcon, HeartIcon, MessageCircleIcon, ZapIcon,
};
use crate::components::{AuthorHeader, PinSaveButton, ResilientImage, SensitiveGuard};
use crate::hooks::use_author_metadata;
use crate::services::aggregation::InteractionCounts;
use crate::stores::{bookmarks, nostr_client};
use crate::utils::article_meta::{
    calculate_read_time, extract_plain_excerpt, get_coordinate, get_hashtags, get_identifier,
    get_image, get_published_at, get_summary, get_title,
};
use crate::utils::nip36;
use crate::utils::{
    format_relative_time_or, format_sats_compact, is_valid_http_url, truncate_pubkey,
};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostr::event::Event as NostrEvent;
use nostr::prelude::{Coordinate, Nip19Coordinate, RelayUrl, ToBech32};

/// Visual layout variant for [`ArticleCard`].
/// Render a keyed hashtag chip for `ArticleCard` loops.
fn render_article_tag_chip(
    tag: String,
    idx: usize,
    on_tag_click: Option<EventHandler<String>>,
) -> Element {
    if let Some(cb) = on_tag_click {
        let tag_click = tag.clone();
        rsx! {
            button {
                key: "tag-{idx}-{tag}",
                r#type: "button",
                class: "px-2 py-0.5 text-[11px] font-medium rounded-full bg-muted/80 text-muted-foreground hover:bg-blue-500/12 hover:text-blue-500 transition cursor-pointer",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    cb.call(tag_click.clone());
                },
                "#{tag}"
            }
        }
    } else {
        rsx! {
            Link {
                key: "tag-{idx}-{tag}",
                to: crate::route_paths::hashtag(&(tag.clone())),
                onclick: move |e: MouseEvent| e.stop_propagation(),
                class: "px-2 py-0.5 text-[11px] font-medium rounded-full bg-muted/80 text-muted-foreground hover:bg-blue-500/12 hover:text-blue-500 transition",
                "#{tag}"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArticleCardVariant {
    /// Balanced editorial card used in grids, Home feed, Profile, Notifications, and embeds.
    #[default]
    Standard,
    /// Broadsheet front-page lead story with wide cover and bold serif display typography.
    Featured,
    /// Compact newspaper side-column dispatch separated by hairline rules.
    Dispatch,
    /// Horizontal reading-stream row (prose left, compact thumbnail right).
    StreamRow,
}

#[derive(Clone, Default)]
struct CoverImeta {
    dim: Option<(u32, u32)>,
    blurhash: Option<String>,
    thumbhash: Option<String>,
    fallbacks: Vec<String>,
    sha256: Option<String>,
}

fn cover_imeta_for_url(event: &NostrEvent, url: &str) -> CoverImeta {
    let mut info = CoverImeta::default();
    for tag in nostrblue_protocol::event::imeta_tags(event) {
        let mut matched = false;
        let mut dim = None;
        let mut blurhash = None;
        let mut thumbhash = None;
        let mut sha256 = None;
        let mut fallbacks = Vec::new();
        for (k, v) in nostrblue_protocol::event::imeta_fields(tag) {
            match k {
                "url" if v == url => matched = true,
                "dim" => {
                    if let Some((w, h)) = v.split_once('x')
                        && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
                        && w > 0
                        && h > 0
                    {
                        dim = Some((w, h));
                    }
                }
                "blurhash" => blurhash = Some(v.to_string()),
                "thumbhash" => thumbhash = Some(v.to_string()),
                "x" => sha256 = Some(v.to_string()),
                "fallback" if is_valid_http_url(v) => fallbacks.push(v.to_string()),
                _ => {}
            }
        }
        if matched {
            info.dim = dim;
            info.blurhash = blurhash;
            info.thumbhash = thumbhash;
            info.fallbacks = fallbacks;
            info.sha256 = sha256;
            break;
        }
    }
    info
}

fn encode_article_naddr(event: &NostrEvent, identifier: &str, relay_hints: &[String]) -> Option<String> {
    let coord = Coordinate::new(event.kind, event.pubkey).identifier(identifier);
    let relays: Vec<RelayUrl> = relay_hints
        .iter()
        .take(2)
        .filter_map(|r| RelayUrl::parse(r).ok())
        .collect();
    Nip19Coordinate::new(coord, relays).to_bech32().ok()
}

#[component]
pub fn ArticleCard(
    event: NostrEvent,
    #[props(default)] variant: ArticleCardVariant,
    #[props(default)] counts: Option<InteractionCounts>,
    /// Optional local reading progress percentage (`0..=100`).
    #[props(default)]
    progress_pct: Option<u8>,
    /// Show quick NIP-51 addressable bookmark toggle button (default `true`).
    #[props(default = true)]
    show_bookmark: bool,
    /// Optional relay hints encoded into the article's `naddr` link.
    #[props(default)]
    relay_hints: Vec<String>,
    /// Optional handler invoked when clicking a topic pill (defaults to navigating to `Route::Hashtag`).
    #[props(default)]
    on_tag_click: Option<EventHandler<String>>,
    /// Render quiet open-feed Web-of-Trust cue beside non-followed trusted authors.
    #[props(default = false)]
    show_wot_cue: bool,
    /// Render follow-authored NIP-56 report warning inside the card (disabled on Home where
    /// `NonNoteFeedCardWrapper` already renders `NoteFollowReportBanner`).
    #[props(default = true)]
    show_report_banner: bool,
) -> Element {
    let nav = use_navigator();
    let title = get_title(&event);
    let summary = get_summary(&event)
        .as_ref()
        .map(|s| s.trim())
        .filter(|t| !t.is_empty())
        .map(|s| s.to_string());
    let image_url = get_image(&event)
        .as_ref()
        .map(|url| url.trim())
        .filter(|url| !url.is_empty() && is_valid_http_url(url))
        .map(|url| url.to_string());
    let cover_meta = image_url
        .as_deref()
        .map(|u| cover_imeta_for_url(&event, u))
        .unwrap_or_default();
    let published_at = get_published_at(&event);
    let hashtags = get_hashtags(&event);
    let identifier = get_identifier(&event);
    let coordinate = get_coordinate(&event);
    let event_id_hex = event.id.to_hex();
    let read_time = calculate_read_time(&event.content);
    let content_warning = nip36::get_content_warning(&event.tags);
    let author_pubkey = event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());
    let mut is_bookmarking = use_signal(|| false);
    if matches!(
        *visibility.read(),
        crate::stores::social::content_policy::VisibilityDecision::Hidden(_)
    ) {
        return rsx! {};
    }

    let timestamp = format_relative_time_or(published_at, "Unknown date");
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|url| !url.trim().is_empty() && is_valid_http_url(url));

    let naddr_opt = identifier
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(|id| encode_article_naddr(&event, id, &relay_hints));

    let Some(naddr) = naddr_opt else {
        return rsx! {
            div { class: "p-4 rounded-xl bg-amber-500/10 border border-amber-500/30 flex items-center gap-2.5 text-sm text-amber-700 dark:text-amber-300",
                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                span { "This article is missing a required identifier (d tag) and cannot be opened." }
            }
        };
    };

    let primary_tag = hashtags.first().cloned();
    let displayed_tags: Vec<String> = hashtags.iter().take(3).cloned().collect();
    let excerpt_max = match variant {
        ArticleCardVariant::Featured => 240,
        ArticleCardVariant::StreamRow => 185,
        ArticleCardVariant::Standard => 155,
        ArticleCardVariant::Dispatch => 110,
    };
    let preview_text = summary
        .unwrap_or_else(|| extract_plain_excerpt(&event.content, Some(&title), excerpt_max));

    let bookmark_ref = coordinate.clone().unwrap_or_else(|| event_id_hex.clone());
    let is_bookmarked = coordinate
        .as_deref()
        .is_some_and(bookmarks::is_bookmarked)
        || bookmarks::is_bookmarked(&event_id_hex);
    let has_signer = *nostr_client::HAS_SIGNER.read();

    let on_bookmark_click = {
        let coord_opt = coordinate.clone();
        let eid = event_id_hex.clone();
        let b_ref = bookmark_ref.clone();
        move |e: MouseEvent| {
            e.stop_propagation();
            if !has_signer || *is_bookmarking.peek() {
                return;
            }
            let coord_clone = coord_opt.clone();
            let eid_clone = eid.clone();
            let target_ref = b_ref.clone();
            is_bookmarking.set(true);
            spawn(async move {
                let already_coord = coord_clone
                    .as_deref()
                    .is_some_and(bookmarks::is_bookmarked_peek);
                let already_eid = bookmarks::is_bookmarked_peek(&eid_clone);
                if already_coord || already_eid {
                    if let Some(c) = coord_clone
                        && already_coord
                    {
                        let _ = bookmarks::unbookmark_event(c).await;
                    }
                    if already_eid {
                        let _ = bookmarks::unbookmark_event(eid_clone).await;
                    }
                } else {
                    let _ = bookmarks::bookmark_event(target_ref).await;
                }
                is_bookmarking.set(false);
            });
        }
    };

    let target_route = crate::route_paths::address(&(naddr.clone()));
    let open_article = move |_evt: MouseEvent| {
        #[cfg(feature = "web")]
        {
            if crate::platform::dom::target_matches(
                _evt.data.as_web_event().as_ref(),
                crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
            ) {
                return;
            }
        }
        let _ = nav.push(target_route.clone());
    };

    let show_progress = progress_pct.filter(|p| (4..95).contains(p));
    let counts_ref = counts.clone();
    let pin_coord = coordinate.clone();
    let pin_eid = event_id_hex.clone();
    let pin_title = title.clone();
    let pin_image = image_url.clone();

    // Shared mini engagement counters + bookmark & pinboard action row.
    let render_meta_actions = |compact: bool| {
        let counts_inner = counts_ref.clone();
        let p_coord = pin_coord.clone();
        let p_eid = pin_eid.clone();
        let p_title = pin_title.clone();
        let p_image = pin_image.clone();
        rsx! {
            div { class: "flex items-center gap-2 text-xs text-muted-foreground shrink-0",
                if let Some(ref c) = counts_inner {
                    if c.zap_amount_sats > 0 {
                        span { class: "inline-flex items-center gap-1 text-amber-600 dark:text-amber-400 font-medium tabular-nums",
                            ZapIcon { class: "w-3.5 h-3.5".to_string(), filled: true }
                            "{format_sats_compact(c.zap_amount_sats)}"
                        }
                    }
                    if !compact && c.likes > 0 {
                        span { class: "inline-flex items-center gap-1 tabular-nums",
                            HeartIcon { class: "w-3.5 h-3.5".to_string(), filled: false }
                            "{c.likes}"
                        }
                    }
                    if !compact && c.replies > 0 {
                        span { class: "inline-flex items-center gap-1 tabular-nums",
                            MessageCircleIcon { class: "w-3.5 h-3.5".to_string(), filled: false }
                            "{c.replies}"
                        }
                    }
                }
                span { class: "inline-flex items-center gap-1 tabular-nums",
                    ClockIcon { class: "w-3.5 h-3.5".to_string() }
                    "{read_time}m"
                }
                if show_bookmark && has_signer {
                    PinSaveButton {
                        content_type: crate::stores::pin_boards_store::PinContentType::Article,
                        reference: if let Some(addr) = p_coord {
                            crate::stores::pin_boards_store::PinReference::Coordinate {
                                address: addr,
                                relay_hint: None,
                            }
                        } else {
                            crate::stores::pin_boards_store::PinReference::Event {
                                id: p_eid,
                                relay_hint: None,
                            }
                        },
                        title: Some(p_title),
                        image: p_image,
                        domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Reading),
                        label: Some("Save to Reading Board".to_string()),
                        icon_only: true,
                    }
                    button {
                        r#type: "button",
                        "aria-label": if is_bookmarked { "Remove from reading list" } else { "Save to reading list" },
                        title: if is_bookmarked { "Saved in Reading List" } else { "Save to Reading List" },
                        disabled: *is_bookmarking.read(),
                        class: if is_bookmarked {
                            "p-1 rounded-md text-blue-500 hover:bg-blue-500/10 transition cursor-pointer"
                        } else {
                            "p-1 rounded-md text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: on_bookmark_click,
                        BookmarkIcon {
                            class: "w-4 h-4".to_string(),
                            filled: is_bookmarked,
                        }
                    }
                }
            }
        }
    };

    let render_tag_chip = |tag: String, idx: usize| render_article_tag_chip(tag, idx, on_tag_click);

    match variant {
        ArticleCardVariant::Featured => rsx! {
            article {
                "data-card-root": "true",
                class: "group relative bg-card rounded-2xl border border-border overflow-hidden hover:border-blue-500/45 hover:shadow-lg transition-all duration-200 cursor-pointer flex flex-col h-full",
                onclick: open_article,
                SensitiveGuard {
                    reason: content_warning,
                    div { class: "flex flex-col h-full",
                        if let Some(img_url) = image_url {
                            div { class: "aspect-[16/9] w-full bg-muted overflow-hidden relative",
                                ResilientImage {
                                    url: img_url,
                                    alt: title.clone(),
                                    class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                                    container_class: "w-full h-full".to_string(),
                                    dim: cover_meta.dim,
                                    blurhash: cover_meta.blurhash,
                                    thumbhash: cover_meta.thumbhash,
                                    fallbacks: cover_meta.fallbacks,
                                    sha256: cover_meta.sha256,
                                    author_pubkey: Some(author_pubkey.clone()),
                                    reserve_aspect: false,
                                }
                            }
                        } else {
                            // Broadsheet typographic header accent when lead story has no cover photo.
                            div { class: "px-6 pt-6 pb-2 border-b border-border/60 bg-gradient-to-br from-blue-500/8 via-transparent to-muted/40",
                                div { class: "flex items-center justify-between text-[11px] font-semibold uppercase tracking-[0.16em] text-blue-500",
                                    span { "Featured Dispatch" }
                                    span { class: "text-muted-foreground", "{read_time} min read" }
                                }
                            }
                        }
                        div { class: "p-5 sm:p-6 flex flex-col flex-1 gap-3.5",
                            if show_report_banner {
                                div { class: "empty:hidden",
                                    crate::components::NoteFollowReportBanner { event_id: event_id_hex.clone() }
                                }
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                if let Some(ref kicker) = primary_tag {
                                    span { class: "text-[11px] font-bold uppercase tracking-[0.14em] text-blue-500",
                                        "{kicker}"
                                    }
                                    span { class: "text-muted-foreground/50 text-xs", "·" }
                                }
                                span { class: "text-xs text-muted-foreground", "{timestamp}" }
                                span { class: "text-muted-foreground/50 text-xs", "·" }
                                span { class: "text-xs text-muted-foreground", "{read_time} min read" }
                            }
                            h2 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold tracking-tight leading-[1.18] text-foreground group-hover:text-blue-500 transition-colors line-clamp-3 text-balance",
                                "{title}"
                            }
                            if !preview_text.is_empty() {
                                p { class: "text-sm sm:text-[15px] text-muted-foreground leading-relaxed line-clamp-3",
                                    "{preview_text}"
                                }
                            }
                            if displayed_tags.len() > 1 {
                                div { class: "flex flex-wrap gap-1.5 pt-0.5",
                                    for (idx, tag) in displayed_tags.into_iter().enumerate() {
                                        {render_tag_chip(tag, idx)}
                                    }
                                }
                            }
                            div { class: "mt-auto pt-4 border-t border-border/60 flex items-center justify-between gap-3",
                                AuthorHeader {
                                    pubkey: author_pubkey.clone(),
                                    name: display_name.clone(),
                                    picture: profile_picture.clone(),
                                    avatar_class: "w-9 h-9 rounded-full overflow-hidden".to_string(),
                                    disc_class: "bg-muted text-xs font-semibold text-muted-foreground".to_string(),
                                    alt: display_name.clone(),
                                    name_class: "text-sm font-semibold hover:underline truncate".to_string(),
                                    badge: if show_wot_cue {
                                        Some(rsx! { crate::components::WotAuthorCue { author_pubkey: author_pubkey.clone() } })
                                    } else {
                                        None
                                    },
                                    subtitle: rsx! {
                                        span { class: "text-xs text-muted-foreground", "{timestamp}" }
                                    },
                                    {render_meta_actions(false)}
                                }
                            }
                        }
                    }
                }
                if let Some(pct) = show_progress {
                    div { class: "h-1 w-full bg-muted",
                        div {
                            class: "h-full bg-blue-500",
                            style: "width: {pct}%;",
                        }
                    }
                }
            }
        },

        ArticleCardVariant::Dispatch => rsx! {
            article {
                "data-card-root": "true",
                class: "group py-4 first:pt-0 last:pb-0 cursor-pointer flex items-start justify-between gap-3.5",
                onclick: open_article,
                SensitiveGuard {
                    reason: content_warning,
                    div { class: "flex items-start justify-between gap-3.5 w-full",
                        div { class: "min-w-0 flex-1 space-y-1.5",
                            if show_report_banner {
                                div { class: "empty:hidden",
                                    crate::components::NoteFollowReportBanner { event_id: event_id_hex.clone() }
                                }
                            }
                            div { class: "flex items-center gap-1.5 text-[11px] text-muted-foreground",
                                if let Some(ref kicker) = primary_tag {
                                    span { class: "font-bold uppercase tracking-[0.12em] text-blue-500 truncate max-w-[120px]",
                                        "{kicker}"
                                    }
                                    span { "·" }
                                }
                                span { class: "truncate", "{display_name}" }
                                if show_wot_cue {
                                    crate::components::WotAuthorCue { author_pubkey: author_pubkey.clone() }
                                }
                            }
                            h3 { class: "nb-font-editorial text-base font-bold leading-snug text-foreground group-hover:text-blue-500 transition-colors line-clamp-2",
                                "{title}"
                            }
                            if !preview_text.is_empty() {
                                p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed",
                                    "{preview_text}"
                                }
                            }
                            div { class: "flex items-center justify-between gap-2 pt-1",
                                span { class: "text-[11px] text-muted-foreground", "{timestamp}" }
                                {render_meta_actions(true)}
                            }
                        }
                        if let Some(img_url) = image_url {
                            div { class: "w-20 h-20 rounded-lg bg-muted overflow-hidden shrink-0 border border-border/50",
                                ResilientImage {
                                    url: img_url,
                                    alt: title.clone(),
                                    class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200".to_string(),
                                    container_class: "w-full h-full".to_string(),
                                    dim: cover_meta.dim,
                                    blurhash: cover_meta.blurhash,
                                    thumbhash: cover_meta.thumbhash,
                                    fallbacks: cover_meta.fallbacks,
                                    sha256: cover_meta.sha256,
                                    author_pubkey: Some(author_pubkey.clone()),
                                    reserve_aspect: false,
                                }
                            }
                        }
                    }
                }
            }
        },

        ArticleCardVariant::StreamRow => rsx! {
            article {
                "data-card-root": "true",
                class: "group py-6 border-b border-border/80 hover:bg-accent/25 transition-colors cursor-pointer px-2 sm:px-3 rounded-xl",
                onclick: open_article,
                SensitiveGuard {
                    reason: content_warning,
                    div { class: "space-y-3",
                        if show_report_banner {
                            div { class: "empty:hidden",
                                crate::components::NoteFollowReportBanner { event_id: event_id_hex.clone() }
                            }
                        }
                        div { class: "flex items-center justify-between gap-2",
                            AuthorHeader {
                                pubkey: author_pubkey.clone(),
                                name: display_name.clone(),
                                picture: profile_picture.clone(),
                                avatar_class: "w-6 h-6 rounded-full overflow-hidden".to_string(),
                                disc_class: "bg-muted text-[10px] font-semibold text-muted-foreground".to_string(),
                                alt: display_name.clone(),
                                name_class: "text-xs font-semibold hover:underline truncate".to_string(),
                                badge: if show_wot_cue {
                                    Some(rsx! { crate::components::WotAuthorCue { author_pubkey: author_pubkey.clone() } })
                                } else {
                                    None
                                },
                                subtitle: rsx! {
                                    span { class: "text-xs text-muted-foreground", "{timestamp}" }
                                },
                                div {}
                            }
                            if let Some(ref kicker) = primary_tag {
                                span { class: "text-[11px] font-semibold uppercase tracking-[0.12em] text-blue-500 shrink-0",
                                    "{kicker}"
                                }
                            }
                        }
                        div { class: "flex items-start justify-between gap-4 sm:gap-6",
                            div { class: "min-w-0 flex-1 space-y-2",
                                h3 { class: "nb-font-editorial text-xl sm:text-2xl font-bold tracking-tight leading-snug text-foreground group-hover:text-blue-500 transition-colors line-clamp-2",
                                    "{title}"
                                }
                                if !preview_text.is_empty() {
                                    p { class: "text-sm text-muted-foreground leading-relaxed line-clamp-2 sm:line-clamp-3",
                                        "{preview_text}"
                                    }
                                }
                            }
                            if let Some(img_url) = image_url {
                                div { class: "w-24 h-20 sm:w-40 sm:h-28 rounded-xl bg-muted overflow-hidden shrink-0 border border-border/60",
                                    ResilientImage {
                                        url: img_url,
                                        alt: title.clone(),
                                        class: "w-full h-full object-cover group-hover:scale-[1.04] transition-transform duration-200".to_string(),
                                        container_class: "w-full h-full".to_string(),
                                        dim: cover_meta.dim,
                                        blurhash: cover_meta.blurhash,
                                        thumbhash: cover_meta.thumbhash,
                                        fallbacks: cover_meta.fallbacks,
                                        sha256: cover_meta.sha256,
                                        author_pubkey: Some(author_pubkey.clone()),
                                        reserve_aspect: false,
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center justify-between gap-3 pt-1",
                            div { class: "flex flex-wrap gap-1.5 min-w-0",
                                for (idx, tag) in displayed_tags.into_iter().enumerate() {
                                    {render_tag_chip(tag, idx)}
                                }
                            }
                            {render_meta_actions(false)}
                        }
                        if let Some(pct) = show_progress {
                            div { class: "h-1 w-full bg-muted rounded-full overflow-hidden",
                                div {
                                    class: "h-full bg-blue-500",
                                    style: "width: {pct}%;",
                                }
                            }
                        }
                    }
                }
            }
        },

        ArticleCardVariant::Standard => {
            let standard_subtitle = if primary_tag.is_none() {
                Some(rsx! {
                    span { class: "text-[11px] text-muted-foreground", "{timestamp}" }
                })
            } else {
                None
            };
            rsx! {
            article {
                "data-card-root": "true",
                class: "group relative bg-card rounded-2xl border border-border overflow-hidden hover:border-blue-500/45 hover:shadow-md transition-all duration-200 cursor-pointer flex flex-col h-full",
                onclick: open_article,
                SensitiveGuard {
                    reason: content_warning,
                    div { class: "flex flex-col h-full",
                        if let Some(img_url) = image_url {
                            div { class: "aspect-[16/9] w-full bg-muted overflow-hidden",
                                ResilientImage {
                                    url: img_url,
                                    alt: title.clone(),
                                    class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-200".to_string(),
                                    container_class: "w-full h-full".to_string(),
                                    dim: cover_meta.dim,
                                    blurhash: cover_meta.blurhash,
                                    thumbhash: cover_meta.thumbhash,
                                    fallbacks: cover_meta.fallbacks,
                                    sha256: cover_meta.sha256,
                                    author_pubkey: Some(author_pubkey.clone()),
                                    reserve_aspect: false,
                                }
                            }
                        }
                        div { class: "p-4 sm:p-5 flex flex-col flex-1 gap-2.5",
                            if show_report_banner {
                                div { class: "empty:hidden",
                                    crate::components::NoteFollowReportBanner { event_id: event_id_hex.clone() }
                                }
                            }
                            if let Some(ref kicker) = primary_tag {
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-[11px] font-bold uppercase tracking-[0.13em] text-blue-500 truncate",
                                        "{kicker}"
                                    }
                                    span { class: "text-[11px] text-muted-foreground shrink-0", "{timestamp}" }
                                }
                            }
                            h3 { class: "nb-font-editorial text-lg sm:text-xl font-bold tracking-tight leading-snug text-foreground group-hover:text-blue-500 transition-colors line-clamp-2",
                                "{title}"
                            }
                            if !preview_text.is_empty() {
                                p { class: "text-sm text-muted-foreground leading-relaxed line-clamp-3",
                                    "{preview_text}"
                                }
                            }
                            if displayed_tags.len() > 1 {
                                div { class: "flex flex-wrap gap-1.5 pt-0.5",
                                    for (idx, tag) in displayed_tags.into_iter().skip(1).enumerate() {
                                        {render_tag_chip(tag, idx + 1)}
                                    }
                                }
                            }
                            div { class: "mt-auto pt-3 border-t border-border/60",
                                AuthorHeader {
                                    pubkey: author_pubkey.clone(),
                                    name: display_name.clone(),
                                    picture: profile_picture.clone(),
                                    avatar_class: "w-7 h-7 rounded-full overflow-hidden".to_string(),
                                    disc_class: "bg-muted text-[11px] font-semibold text-muted-foreground".to_string(),
                                    alt: display_name.clone(),
                                    name_class: "text-xs font-semibold hover:underline truncate".to_string(),
                                    badge: if show_wot_cue {
                                        Some(rsx! { crate::components::WotAuthorCue { author_pubkey: author_pubkey.clone() } })
                                    } else {
                                        None
                                    },
                                    subtitle: standard_subtitle,
                                    {render_meta_actions(true)}
                                }
                            }
                        }
                    }
                }
                if let Some(pct) = show_progress {
                    div { class: "h-1 w-full bg-muted",
                        div {
                            class: "h-full bg-blue-500",
                            style: "width: {pct}%;",
                        }
                    }
                }
            }
            }
        }
    }
}

/// Skeleton loader for standard editorial article cards.
#[component]
pub fn ArticleCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-2xl border border-border overflow-hidden animate-pulse",
            div { class: "aspect-[16/9] w-full bg-muted" }
            div { class: "p-5 space-y-3",
                div { class: "flex items-center justify-between",
                    div { class: "h-3 w-16 bg-muted rounded" }
                    div { class: "h-3 w-12 bg-muted rounded" }
                }
                div { class: "h-6 bg-muted rounded w-5/6" }
                div { class: "h-5 bg-muted rounded w-2/3" }
                div { class: "space-y-1.5 pt-1",
                    div { class: "h-3.5 bg-muted rounded w-full" }
                    div { class: "h-3.5 bg-muted rounded w-4/5" }
                }
                div { class: "flex items-center justify-between pt-3 border-t border-border/60",
                    div { class: "flex items-center gap-2",
                        div { class: "w-7 h-7 rounded-full bg-muted" }
                        div { class: "h-3.5 w-24 bg-muted rounded" }
                    }
                    div { class: "h-3.5 w-14 bg-muted rounded" }
                }
            }
        }
    }
}

/// Skeleton loader for the broadsheet front-page lead + dispatches hero.
#[component]
pub fn ArticleFrontPageSkeleton() -> Element {
    rsx! {
        div { class: "grid grid-cols-1 lg:grid-cols-12 gap-6 animate-pulse",
            div { class: "lg:col-span-8 bg-card rounded-2xl border border-border overflow-hidden",
                div { class: "aspect-[16/9] w-full bg-muted" }
                div { class: "p-6 space-y-3.5",
                    div { class: "h-3 w-36 bg-muted rounded" }
                    div { class: "h-8 bg-muted rounded w-4/5" }
                    div { class: "h-4 bg-muted rounded w-full" }
                    div { class: "h-4 bg-muted rounded w-2/3" }
                }
            }
            div { class: "lg:col-span-4 bg-card rounded-2xl border border-border p-5 divide-y divide-border/70",
                for i in 0..3 {
                    div {
                        key: "dispatch-skel-{i}",
                        class: "py-4 first:pt-0 last:pb-0 flex items-start gap-3",
                        div { class: "flex-1 space-y-2",
                            div { class: "h-3 w-20 bg-muted rounded" }
                            div { class: "h-4 w-full bg-muted rounded" }
                            div { class: "h-4 w-3/4 bg-muted rounded" }
                        }
                        div { class: "w-16 h-16 rounded-lg bg-muted shrink-0" }
                    }
                }
            }
        }
    }
}

/// Skeleton loader for Stream-mode horizontal rows.
#[component]
pub fn ArticleStreamRowSkeleton() -> Element {
    rsx! {
        div { class: "py-6 border-b border-border/80 animate-pulse space-y-3",
            div { class: "flex items-center gap-2",
                div { class: "w-6 h-6 rounded-full bg-muted" }
                div { class: "h-3 w-28 bg-muted rounded" }
            }
            div { class: "flex items-start justify-between gap-6",
                div { class: "flex-1 space-y-2",
                    div { class: "h-6 w-3/4 bg-muted rounded" }
                    div { class: "h-4 w-full bg-muted rounded" }
                    div { class: "h-4 w-2/3 bg-muted rounded" }
                }
                div { class: "w-24 h-20 sm:w-40 sm:h-28 rounded-xl bg-muted shrink-0" }
            }
        }
    }
}
