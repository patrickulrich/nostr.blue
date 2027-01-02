//! Sticky reading bar (with 2px scroll-progress hairline) and Editorial Article Hero.

use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, ChevronLeftAlt3Icon, EditIcon, EyeIcon, EyeOffIcon,
    HighlighterIcon, ListIcon, ShareIcon, ZapIcon,
};
use crate::components::{
    Nip05Badge, NoteFollowReportBanner, ProfileTrustBadge, ReadAloudButton, ResilientImage,
    SensitiveGuard, UserAvatar,
};
use crate::hooks::{use_author_metadata, use_follow_action};
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, bookmarks, nostr_client};
use crate::utils::article_meta::{
    get_coordinate, get_hashtags, get_image, get_published_at, get_summary, get_title,
    updated_at_worth_showing, word_count,
};
use crate::utils::{format_sats_compact, is_valid_http_url, nip36, truncate_pubkey};
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;

fn format_editorial_date(ts_secs: u64) -> String {
    chrono::DateTime::from_timestamp(ts_secs as i64, 0)
        .map(|dt| dt.format("%b %-d, %Y").to_string())
        .unwrap_or_else(|| "Unknown date".to_string())
}

/// Minimalist sticky reading top bar with scroll-progress hairline and reader controls.
#[component]
pub fn ArticleReaderTopBar(
    title: String,
    compact_title_visible: bool,
    scroll_pct: u8,
    read_time_mins: usize,
    has_headings: bool,
    highlights_count: usize,
    focus_mode: bool,
    show_toc_rail: bool,
    show_highlights_rail: bool,
    is_author: bool,
    naddr: String,
    event: Option<NostrEvent>,
    on_toggle_toc: EventHandler<()>,
    on_toggle_highlights: EventHandler<()>,
    on_open_display: EventHandler<()>,
    on_toggle_focus: EventHandler<()>,
) -> Element {
    let remaining_mins = {
        let ratio = (100u8.saturating_sub(scroll_pct)) as f64 / 100.0;
        ((read_time_mins.max(1) as f64) * ratio).ceil().max(1.0) as usize
    };

    rsx! {
        header {
            class: if focus_mode {
                "sticky top-0 z-20 bg-background/70 backdrop-blur-xl border-b border-border/50 transition-opacity hover:opacity-100 opacity-75"
            } else {
                "sticky top-0 z-20 bg-background/85 backdrop-blur-xl border-b border-border"
            },
            div { class: "max-w-[1380px] mx-auto px-3 sm:px-5 h-13 flex items-center justify-between gap-2",
                // Left: back link + scroll-revealed compact title
                div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                    Link {
                        to: crate::route_paths::articles(),
                        class: "inline-flex items-center gap-1.5 text-sm font-medium text-muted-foreground hover:text-foreground transition shrink-0",
                        ChevronLeftAlt3Icon { class: "w-4 h-4".to_string() }
                        span { class: "hidden sm:inline", "Articles" }
                    }
                    if compact_title_visible && !title.is_empty() {
                        span { class: "text-border hidden sm:inline", "/" }
                        span { class: "nb-font-editorial text-sm font-semibold text-foreground truncate",
                            "{title}"
                        }
                    }
                }

                // Right: remaining reading time + reader tools
                div { class: "flex items-center gap-1 shrink-0",
                    if (3..98).contains(&scroll_pct) {
                        span { class: "hidden md:inline-flex text-[11px] font-medium text-muted-foreground px-2 tabular-nums",
                            "{remaining_mins}m left"
                        }
                    }

                    if has_headings {
                        button {
                            r#type: "button",
                            title: "Table of Contents",
                            aria_label: "Toggle table of contents",
                            class: if show_toc_rail {
                                "p-2 rounded-full bg-blue-500/12 text-blue-500 transition cursor-pointer"
                            } else {
                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| on_toggle_toc.call(()),
                            ListIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    button {
                        r#type: "button",
                        title: "Article Highlights",
                        aria_label: "Toggle highlights",
                        class: if show_highlights_rail {
                            "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 text-xs font-semibold transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium transition cursor-pointer"
                        },
                        onclick: move |_| on_toggle_highlights.call(()),
                        HighlighterIcon { class: "w-4 h-4".to_string() }
                        if highlights_count > 0 {
                            span { class: "tabular-nums", "{highlights_count}" }
                        }
                    }

                    if let Some(ref ev) = event {
                        ReadAloudButton {
                            text: ev.content.clone(),
                            title: Some(title.clone()),
                            compact: true,
                        }
                    }

                    button {
                        r#type: "button",
                        title: "Reading Display (Font, Size, Surface)",
                        aria_label: "Reading display settings",
                        class: "px-2.5 py-1.5 rounded-full text-xs font-serif font-bold text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_open_display.call(()),
                        "Aa"
                    }

                    button {
                        r#type: "button",
                        title: if focus_mode { "Exit Focus Mode" } else { "Focus Mode" },
                        aria_label: if focus_mode { "Exit focus mode" } else { "Enter focus mode" },
                        class: if focus_mode {
                            "hidden sm:inline-flex p-2 rounded-full bg-blue-500/12 text-blue-500 transition cursor-pointer"
                        } else {
                            "hidden sm:inline-flex p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| on_toggle_focus.call(()),
                        if focus_mode {
                            EyeOffIcon { class: "w-4 h-4".to_string() }
                        } else {
                            EyeIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    if is_author {
                        Link {
                            to: crate::route_paths::article_new(Some(&(naddr.clone()))),
                            title: "Edit published article",
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full border border-border text-xs font-semibold text-foreground hover:bg-accent transition",
                            EditIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Edit" }
                        }
                    }

                    if let Some(ref ev) = event {
                        ContentMenu {
                            content_type: ContentMenuType::Article,
                            author_pubkey: ev.pubkey.to_hex(),
                            naddr: naddr.clone(),
                            event_id: Some(ev.id.to_hex()),
                            title: Some(get_title(ev)),
                            assertion_ref: Some(
                                nostrblue_protocol::attestations::assertion_ref_for_event(ev),
                            ),
                        }
                    }
                }
            }
            // 2px reading progress hairline
            div { class: "h-[2px] w-full bg-border/30 overflow-hidden",
                div {
                    class: "h-full bg-gradient-to-r from-blue-500 to-blue-400 transition-[width] duration-150 ease-out",
                    style: "width: {scroll_pct}%;",
                }
            }
        }
    }
}

/// Editorial Hero header inside the scroll column: kickers, serif headline,
/// standfirst, author byline + follow button + smart Published/Updated metadata,
/// quick actions, and wide-bleed `ResilientImage` hero cover.
#[component]
pub fn ArticleEditorialHero(
    event: NostrEvent,
    read_time_mins: usize,
    total_zap_sats: u64,
    on_open_zap: EventHandler<()>,
    on_open_share: EventHandler<()>,
    on_open_trust_sheet: EventHandler<()>,
) -> Element {
    let title = get_title(&event);
    let summary = get_summary(&event)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let image_url = get_image(&event)
        .map(|s| s.trim().to_string())
        .filter(|u| !u.is_empty() && is_valid_http_url(u));
    let hashtags = get_hashtags(&event);
    let published_at = get_published_at(&event);
    let updated_at = updated_at_worth_showing(published_at, event.created_at.as_secs());
    let words = word_count(&event.content);
    let content_warning = nip36::get_content_warning(&event.tags);

    let author_pubkey = event.pubkey.to_hex();
    let author_meta = use_author_metadata(author_pubkey.clone());
    let follow = use_follow_action(author_pubkey.clone());
    let is_self = auth_store::get_pubkey()
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&author_pubkey));

    let display_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let profile_picture = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| !u.trim().is_empty() && is_valid_http_url(u));
    let nip05 = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.nip05.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let coord = get_coordinate(&event);
    let eid_hex = event.id.to_hex();
    let bookmark_ref = coord.clone().unwrap_or_else(|| eid_hex.clone());
    let is_bookmarked = coord
        .as_deref()
        .is_some_and(bookmarks::is_bookmarked)
        || bookmarks::is_bookmarked(&eid_hex);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let mut bookmark_busy = use_signal(|| false);

    let toggle_bookmark = {
        let coord_c = coord.clone();
        let eid_c = eid_hex.clone();
        let target = bookmark_ref.clone();
        move |_| {
            if !has_signer || *bookmark_busy.peek() {
                return;
            }
            let coord_inner = coord_c.clone();
            let eid_inner = eid_c.clone();
            let target_inner = target.clone();
            bookmark_busy.set(true);
            spawn(async move {
                let has_c = coord_inner
                    .as_deref()
                    .is_some_and(bookmarks::is_bookmarked_peek);
                let has_e = bookmarks::is_bookmarked_peek(&eid_inner);
                if has_c || has_e {
                    if let Some(c) = coord_inner
                        && has_c
                    {
                        let _ = bookmarks::unbookmark_event(c).await;
                    }
                    if has_e {
                        let _ = bookmarks::unbookmark_event(eid_inner).await;
                    }
                } else {
                    let _ = bookmarks::bookmark_event(target_inner).await;
                }
                bookmark_busy.set(false);
            });
        }
    };

    let pub_date = format_editorial_date(published_at);
    let upd_date = updated_at.map(format_editorial_date);
    let author_follow_reports = if is_self {
        Vec::new()
    } else {
        wot_store::follow_reports_for_pubkey(&author_pubkey)
    };

    rsx! {
        div { class: "space-y-6 pb-8",
            // Follow-authored NIP-56 event & author warnings
            div { class: "space-y-2 empty:hidden",
                NoteFollowReportBanner { event_id: eid_hex.clone() }
                if !author_follow_reports.is_empty() {
                    button {
                        r#type: "button",
                        class: "w-full text-left rounded-xl border border-destructive/40 bg-destructive/10 hover:bg-destructive/15 px-3 py-2 text-xs text-destructive flex items-center justify-between gap-2 transition cursor-pointer",
                        onclick: move |_| on_open_trust_sheet.call(()),
                        div { class: "flex items-center gap-2 min-w-0",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "truncate",
                                if author_follow_reports.len() == 1 {
                                    "Author reported by 1 account you follow ({author_follow_reports[0].report_type})"
                                } else {
                                    "Author reported by {author_follow_reports.len()} accounts you follow ({author_follow_reports[0].report_type})"
                                }
                            }
                        }
                        span { class: "font-semibold underline shrink-0", "Inspect" }
                    }
                }
            }

            // Topic kickers
            if !hashtags.is_empty() {
                div { class: "flex items-center flex-wrap gap-2",
                    for tag in hashtags.iter().take(6) {
                        Link {
                            key: "hero-tag-{tag}",
                            to: crate::route_paths::hashtag(&(tag.clone())),
                            class: "px-2.5 py-0.5 text-[11px] font-bold uppercase tracking-[0.12em] rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 transition",
                            "#{tag}"
                        }
                    }
                }
            }

            // Editorial serif display headline
            h1 { class: "nb-font-editorial text-3xl sm:text-4xl md:text-[44px] font-bold tracking-tight leading-[1.12] text-balance",
                "{title}"
            }

            // Standfirst / summary
            if let Some(ref sum) = summary {
                p { class: "text-lg sm:text-xl text-muted-foreground nb-paper-muted leading-relaxed font-normal",
                    "{sum}"
                }
            }

            // Author byline & quick action bar
            div { class: "flex items-center justify-between flex-wrap gap-4 py-4 border-y border-border/80",
                div { class: "flex items-center gap-3 min-w-0",
                    Link {
                        to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey))),
                        class: "shrink-0 hover:opacity-90 transition",
                        UserAvatar {
                            picture: profile_picture,
                            name: display_name.clone(),
                            class: "w-11 h-11 rounded-full overflow-hidden".to_string(),
                            disc_class: "bg-muted text-base font-semibold text-muted-foreground".to_string(),
                            alt: display_name.clone(),
                        }
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-2 flex-wrap",
                            Link {
                                to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey))),
                                class: "font-semibold text-sm sm:text-base hover:underline truncate",
                                "{display_name}"
                            }
                            if let Some(ref handle) = nip05 {
                                Nip05Badge {
                                    pubkey: author_pubkey.clone(),
                                    nip05: handle.clone(),
                                    show_address: true,
                                }
                            }
                            ProfileTrustBadge {
                                pubkey_hex: author_pubkey.clone(),
                                is_own_profile: is_self,
                                on_open_sheet: on_open_trust_sheet,
                            }
                            if !is_self && has_signer {
                                button {
                                    r#type: "button",
                                    disabled: follow.disabled(),
                                    class: if *follow.is_following.read() {
                                        "px-2.5 py-0.5 rounded-full text-[11px] font-semibold border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-blue-500/12 text-blue-500 hover:bg-blue-500/20 transition cursor-pointer"
                                    },
                                    onclick: move |_| follow.toggle.call(()),
                                    if *follow.is_following.read() {
                                        "Following"
                                    } else {
                                        "Follow"
                                    }
                                }
                            }
                        }
                        div { class: "text-xs text-muted-foreground nb-paper-muted flex items-center flex-wrap gap-x-1.5 gap-y-0.5 mt-0.5",
                            span { "Published {pub_date}" }
                            if let Some(ref u) = upd_date {
                                span { "·" }
                                span { "Updated {u}" }
                            }
                            span { "·" }
                            span { "{read_time_mins} min read ({words} words)" }
                        }
                    }
                }

                // Compact hero actions
                div { class: "flex items-center gap-1.5 shrink-0",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-amber-500 hover:bg-amber-500/10 transition cursor-pointer",
                        title: "Zap article",
                        onclick: move |_| on_open_zap.call(()),
                        ZapIcon {
                            class: if total_zap_sats > 0 {
                                "w-4 h-4 text-amber-500".to_string()
                            } else {
                                "w-4 h-4".to_string()
                            },
                            filled: total_zap_sats > 0,
                        }
                        if total_zap_sats > 0 {
                            span { class: "text-amber-600 dark:text-amber-400 font-semibold tabular-nums",
                                "{format_sats_compact(total_zap_sats)}"
                            }
                        }
                    }
                    if has_signer {
                        button {
                            r#type: "button",
                            disabled: *bookmark_busy.read(),
                            title: if is_bookmarked { "Saved in Reading List" } else { "Save to Reading List" },
                            aria_label: if is_bookmarked { "Remove bookmark" } else { "Bookmark article" },
                            class: if is_bookmarked {
                                "p-2 rounded-full text-blue-500 bg-blue-500/10 transition cursor-pointer"
                            } else {
                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            onclick: toggle_bookmark,
                            BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                        }
                    }
                    button {
                        r#type: "button",
                        title: "Share article",
                        aria_label: "Share article",
                        class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_open_share.call(()),
                        ShareIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            // Wide hero cover image (opens Lightbox on click, protected by SensitiveGuard)
            if let Some(img_url) = image_url {
                {
                    let img_for_lb = img_url.clone();
                    let title_for_lb = title.clone();
                    let author_for_lb = author_pubkey.clone();
                    rsx! {
                        SensitiveGuard {
                            reason: content_warning,
                            div {
                                class: "rounded-2xl overflow-hidden border border-border/60 shadow-sm cursor-zoom-in bg-muted/40",
                                onclick: move |_| {
                                    let mut lb = LightboxImage::simple(
                                        img_for_lb.clone(),
                                        Some(title_for_lb.clone()),
                                    );
                                    lb.author_pubkey = Some(author_for_lb.clone());
                                    open_lightbox(vec![lb], 0);
                                },
                                ResilientImage {
                                    url: img_url,
                                    alt: title.clone(),
                                    class: "w-full h-auto max-h-[540px] object-cover".to_string(),
                                    container_class: "w-full".to_string(),
                                    author_pubkey: Some(author_pubkey.clone()),
                                    reserve_aspect: false,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
