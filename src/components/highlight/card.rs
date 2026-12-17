//! Highlight Card Component (NIP-84)
//!
//! Rich interactive display card for a Kind 9802 highlight event with:
//! - AuthorHeader & relative timestamp
//! - NIP-32 ribbon color border & quote styling
//! - Reflection commentary callout & mood/topic chips
//! - In-app "Read in Context" deep links for Bible/Quran (NIP-73 / legacy URLs)
//! - Full Nostr social bar: reactions (NIP-25), comments (NIP-22), zaps (NIP-57),
//!   share/quote, bookmarks (NIP-51), and Visual Verse Card generation
use crate::components::icons::{
    BibleIcon, BookmarkIcon, ExternalLinkIcon, MessageCircleIcon, QuranIcon, ShareIcon,
    ZapFilledIcon, ZapOutlineIcon,
};
#[cfg(feature = "scripture")]
use crate::components::icons::{BookOpenIcon, ImageAltIcon};
#[cfg(feature = "scripture")]
use crate::components::scripture::VerseCardModal;
use crate::components::{
    AuthorHeader, ReactionButton, ReplyComposer, SensitiveContent, ShareModal, ShareTarget,
    ZapModal,
};
use crate::hooks::{
    format_count, get_global_interaction, use_author_metadata, use_reaction,
};
use crate::routes::Route;
use crate::stores::bookmarks;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::utils::format_sats_compact;
use crate::utils::nip36;
use crate::utils::nip84::{self, HighlightColor, HighlightSource, ScriptureHighlightRef};
use crate::utils::nips::nip19_urls::note_route_id_with_kind;
use crate::utils::{format_relative_time_or, is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use std::time::Duration;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;

/// Structural hashtags omitted from the decorative mood pill row.
const STRUCTURAL_TAGS: &[&str] = &["bible", "quran", "scripture", "faith", "highlight"];

/// Props for the HighlightCard component
#[derive(Props, Clone, PartialEq)]
pub struct HighlightCardProps {
    /// The Kind 9802 highlight event
    pub event: NostrEvent,
    /// When true (e.g. inside VerseSocialSheet), hides the redundant "Read in Context" footer.
    #[props(default = false)]
    pub compact_context: bool,
    /// Optional authoritative reply count (e.g. from HighlightViewer's comment thread).
    #[props(default = None)]
    pub replies_count: Option<usize>,
    /// Optional callback when the user publishes a NIP-22 reply from this card.
    #[props(default = None)]
    pub on_comment_created: Option<EventHandler<NostrEvent>>,
}

/// Interactive card for a Kind 9802 highlight event
#[component]
pub fn HighlightCard(props: HighlightCardProps) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(props.event.clone());
    let highlight = match nip84::parse_highlight(&props.event) {
        Some(h) => h,
        None => return rsx! {},
    };
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let event_id_hex = props.event.id.to_hex();
    let author_pubkey = highlight.pubkey.clone();
    let created_at = highlight.created_at;
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let timestamp = format_relative_time_or(created_at, "Unknown");
    let has_signer = *HAS_SIGNER.read();
    let toast = consume_toast();

    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|url| is_valid_http_url(url));
    let lud16 = author_metadata.read().as_ref().and_then(|m| m.lud16.clone());
    let lud06 = author_metadata.read().as_ref().and_then(|m| m.lud06.clone());

    let counts = get_global_interaction(&event_id_hex);
    let reaction = use_reaction(
        event_id_hex.clone(),
        author_pubkey.clone(),
        counts.as_ref(),
    );
    let is_bookmarked = bookmarks::is_bookmarked(&event_id_hex);

    let mut local_reply_delta = use_signal(|| 0usize);
    let mut show_reply_composer = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    #[cfg(feature = "scripture")]
    let mut show_verse_card = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);

    let effective_replies = props
        .replies_count
        .unwrap_or_else(|| counts.as_ref().map(|c| c.replies).unwrap_or(0) + *local_reply_delta.read());
    let zap_sats = counts.as_ref().map(|c| c.zap_amount_sats).unwrap_or(0);
    let is_zapped = counts.as_ref().and_then(|c| c.user_zapped).unwrap_or(false);

    let content_warning = nip36::get_content_warning(&props.event.tags);
    let ribbon_color = highlight.color.unwrap_or(HighlightColor::Gold);
    let has_explicit_color = highlight.color.is_some() || highlight.scripture_ref.is_some();
    let border_class = if has_explicit_color {
        ribbon_color.border_class()
    } else {
        "border-primary"
    };

    let mood_tags: Vec<String> = highlight
        .hashtags
        .iter()
        .filter(|t| !STRUCTURAL_TAGS.contains(&t.as_str()))
        .take(5)
        .cloned()
        .collect();

    let source_display = if highlight.scripture_ref.is_none() {
        get_source_display(&highlight.source)
    } else {
        None
    };

    let viewer_route = Route::AddressViewer {
        address: note_route_id_with_kind(
            &event_id_hex,
            Some(&author_pubkey),
            Some(props.event.kind),
        ),
    };
    let viewer_route_click = viewer_route.clone();
    let nav = use_navigator();

    let event_id_bookmark = event_id_hex.clone();
    let event_for_reply = props.event.clone();
    let event_for_share = props.event.clone();
    let on_comment_cb = props.on_comment_created;

    let tradition_badge = highlight.scripture_ref.as_ref().map(|sref| match sref {
        ScriptureHighlightRef::Bible { .. } => ("Bible", true),
        ScriptureHighlightRef::Quran { .. } => ("Quran", false),
    });

    #[cfg(feature = "scripture")]
    let scripture_context_route: Option<(Route, String)> =
        highlight.scripture_ref.as_ref().map(|sref| match sref {
            ScriptureHighlightRef::Bible {
                book,
                chapter,
                verses,
                translation,
            } => {
                let trans = translation
                    .clone()
                    .unwrap_or_else(|| crate::stores::bible_store::DEFAULT_TRANSLATION.to_string());
                let label = highlight.context.clone().unwrap_or_else(|| {
                    if let Some(v) = verses.first() {
                        format!("{book} {chapter}:{v} ({trans})")
                    } else {
                        format!("{book} {chapter} ({trans})")
                    }
                });
                (
                    Route::FaithBibleChapter {
                        translation: trans,
                        book: book.clone(),
                        chapter: *chapter,
                        verse: verses.first().copied(),
                    },
                    label,
                )
            }
            ScriptureHighlightRef::Quran { surah, ayahs, .. } => {
                let label = highlight.context.clone().unwrap_or_else(|| {
                    if let Some(a) = ayahs.first() {
                        format!("Surah {surah}:{a}")
                    } else {
                        format!("Surah {surah}")
                    }
                });
                (
                    Route::FaithQuranSurah {
                        surah: *surah,
                        ayah: ayahs.first().copied(),
                    },
                    label,
                )
            }
        });

    #[cfg(feature = "scripture")]
    let verse_card_ref = highlight
        .context
        .clone()
        .unwrap_or_else(|| "Scripture Highlight".to_string());
    #[cfg(feature = "scripture")]
    let (verse_card_url, verse_card_is_quran) = match highlight.scripture_ref.as_ref() {
        Some(ScriptureHighlightRef::Bible {
            book,
            chapter,
            verses,
            translation,
        }) => {
            let trans = translation
                .as_deref()
                .unwrap_or(crate::stores::bible_store::DEFAULT_TRANSLATION);
            (
                Some(crate::stores::bible_store::get_nostr_blue_bible_verse_url(
                    trans,
                    book,
                    *chapter,
                    verses.first().copied(),
                )),
                false,
            )
        }
        Some(ScriptureHighlightRef::Quran { surah, ayahs, .. }) => (
            Some(crate::stores::quran_store::get_nostr_blue_quran_faith_url(
                *surah,
                ayahs.first().copied(),
            )),
            true,
        ),
        None => (None, false),
    };

    rsx! {
        article {
            class: "bg-card rounded-xl border border-border shadow-xs hover:border-primary/40 transition-all p-4 cursor-pointer",
            onclick: move |_evt: MouseEvent| {
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                nav.push(viewer_route_click.clone());
            },
            // Header: author + timestamp + scripture/color badge
            div { class: "mb-3",
                AuthorHeader {
                    pubkey: author_pubkey.clone(),
                    name: display_name.clone(),
                    picture: profile_picture.clone(),
                    avatar_class: "w-8 h-8 rounded-full".to_string(),
                    disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                    subtitle: Some(rsx! {
                        div { class: "text-xs text-muted-foreground", "{timestamp}" }
                    }),
                    if let Some((badge_label, is_bible)) = tradition_badge {
                        span {
                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium shrink-0 {ribbon_color.badge_class()}",
                            if is_bible {
                                BibleIcon { class: "w-3 h-3".to_string() }
                            } else {
                                QuranIcon { class: "w-3 h-3".to_string() }
                            }
                            "{badge_label}"
                        }
                    } else if highlight.color.is_some() {
                        span {
                            class: "w-2.5 h-2.5 rounded-full shrink-0 {ribbon_color.swatch_class()}",
                            title: "{ribbon_color.label()} highlight",
                        }
                    }
                }
            }

            // Highlighted Passage Quote with Color Ribbon
            div { class: "border-l-4 {border_class} pl-4 py-1 mb-3 rounded-r-md",
                {
                    let highlight_text = rsx! {
                        p { class: "font-serif text-foreground leading-relaxed text-[1.05rem] whitespace-pre-wrap",
                            "“{highlight.content}”"
                        }
                    };
                    if let Some(reason) = content_warning {
                        rsx! { SensitiveContent { reason, {highlight_text} } }
                    } else {
                        highlight_text
                    }
                }
                if let Some(ref ctx) = highlight.context {
                    if props.compact_context || highlight.scripture_ref.is_none() {
                        p { class: "text-xs font-medium text-muted-foreground mt-2",
                            "— {ctx}"
                        }
                    }
                }
            }

            // Personal Reflection / Commentary Callout
            if let Some(ref comment) = highlight.comment {
                if !comment.trim().is_empty() {
                    div { class: "mb-3 px-3.5 py-2.5 rounded-lg bg-muted/40 border border-border/60 text-sm text-foreground leading-relaxed whitespace-pre-wrap",
                        "{comment}"
                    }
                }
            }

            // Mood / Topic Hashtag Pills
            if !mood_tags.is_empty() {
                div { class: "flex flex-wrap gap-1.5 mb-3",
                    for tag in mood_tags.iter() {
                        span {
                            key: "{tag}",
                            class: "px-2 py-0.5 rounded-full bg-secondary/70 text-muted-foreground text-[11px] font-medium",
                            "#{tag}"
                        }
                    }
                }
            }

            // In-app Scripture "Read in Context" bar
            if !props.compact_context {
                {
                    #[cfg(feature = "scripture")]
                    if let Some((route, label)) = scripture_context_route.clone() {
                        rsx! {
                            div {
                                class: "mb-3",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                Link {
                                    to: route,
                                    class: "inline-flex items-center gap-2 px-3 py-1.5 rounded-lg bg-secondary/50 hover:bg-secondary text-xs font-medium text-foreground transition max-w-full",
                                    BookOpenIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                    span { class: "truncate", "{label}" }
                                    span { class: "text-muted-foreground shrink-0", "· Read in Context →" }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                    #[cfg(not(feature = "scripture"))]
                    rsx! {}
                }
            }

            // Non-scripture source bar (URL, Nostr Article, or Event)
            if !props.compact_context {
                if let Some((source_icon, source_text, source_url)) = source_display {
                    div {
                        class: "mb-3 px-3 py-2 rounded-lg bg-secondary/35 border border-border/50",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        if let Some(url) = source_url {
                            a {
                                href: "{url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "flex items-center gap-2 text-xs text-muted-foreground hover:text-foreground transition-colors",
                                span { "{source_icon}" }
                                span { class: "truncate flex-1", "{source_text}" }
                                ExternalLinkIcon { class: "w-3 h-3 shrink-0 opacity-70".to_string() }
                            }
                        } else {
                            div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                                span { "{source_icon}" }
                                span { class: "truncate", "{source_text}" }
                            }
                        }
                    }
                }
            }

            // Interactive Nostr Social Bar
            div {
                class: "flex items-center justify-between pt-2.5 border-t border-border/50 -mx-1",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "flex items-center gap-1 sm:gap-2",
                    // Reaction (NIP-25)
                    ReactionButton {
                        reaction: reaction.clone(),
                        has_signer,
                        icon_class: "w-4 h-4".to_string(),
                    }

                    // Comment / Reply (NIP-22)
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2 py-1.5 rounded text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 transition text-xs",
                        title: "Reply to reflection",
                        aria_label: "Reply",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_reply_composer.set(true);
                        },
                        MessageCircleIcon { class: "w-4 h-4".to_string(), filled: false }
                        if effective_replies > 0 {
                            span { "{format_count(effective_replies)}" }
                        }
                    }

                    // Zap (NIP-57)
                    if lud16.is_some() || lud06.is_some() || zap_sats > 0 {
                        button {
                            r#type: "button",
                            class: if is_zapped {
                                "inline-flex items-center gap-1 px-2 py-1.5 rounded text-amber-500 hover:bg-amber-500/10 transition text-xs"
                            } else {
                                "inline-flex items-center gap-1 px-2 py-1.5 rounded text-muted-foreground hover:text-amber-500 hover:bg-amber-500/10 transition text-xs"
                            },
                            title: "Zap author",
                            aria_label: "Zap",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_zap_modal.set(true);
                            },
                            if is_zapped {
                                ZapFilledIcon { class: "w-4 h-4".to_string() }
                            } else {
                                ZapOutlineIcon { class: "w-4 h-4".to_string() }
                            }
                            if zap_sats > 0 {
                                span { "{format_sats_compact(zap_sats)}" }
                            }
                        }
                    }

                    // Share / Quote
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2 py-1.5 rounded text-muted-foreground hover:text-foreground hover:bg-accent transition text-xs",
                        title: "Share or quote highlight",
                        aria_label: "Share",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_share_modal.set(true);
                        },
                        ShareIcon { class: "w-4 h-4".to_string() }
                    }

                    // Visual Verse Card (scripture highlights only)
                    {
                        #[cfg(feature = "scripture")]
                        if highlight.scripture_ref.is_some() {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2 py-1.5 rounded text-muted-foreground hover:text-primary hover:bg-primary/10 transition text-xs",
                                    title: "Create Verse Card image",
                                    aria_label: "Verse Card",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_verse_card.set(true);
                                    },
                                    ImageAltIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                        #[cfg(not(feature = "scripture"))]
                        rsx! {}
                    }
                }

                // Right actions: Bookmark + Thread link
                div { class: "flex items-center gap-1",
                    button {
                        r#type: "button",
                        disabled: !has_signer || *is_bookmarking.read(),
                        class: if is_bookmarked {
                            "inline-flex items-center px-2 py-1.5 rounded text-blue-500 hover:bg-blue-500/10 transition"
                        } else {
                            "inline-flex items-center px-2 py-1.5 rounded text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 transition disabled:opacity-40"
                        },
                        title: if is_bookmarked { "Remove bookmark" } else { "Bookmark highlight" },
                        aria_label: "Bookmark",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            if !has_signer || *is_bookmarking.read() {
                                return;
                            }
                            let id = event_id_bookmark.clone();
                            let was_bookmarked = is_bookmarked;
                            let toast_c = toast;
                            is_bookmarking.set(true);
                            spawn(async move {
                                let res = if was_bookmarked {
                                    bookmarks::unbookmark_event(id).await
                                } else {
                                    bookmarks::bookmark_event(id).await
                                };
                                is_bookmarking.set(false);
                                if let Err(err) = res {
                                    toast_c.error(
                                        "Bookmark failed".to_string(),
                                        ToastOptions::new()
                                            .description(err)
                                            .duration(Duration::from_secs(3)),
                                    );
                                }
                            });
                        },
                        BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                    }
                }
            }

            // Modals
            if *show_reply_composer.read() {
                ReplyComposer {
                    target: event_for_reply.clone(),
                    root_event: Some(event_for_reply.clone()),
                    on_close: move |_| show_reply_composer.set(false),
                    on_success: move |comment_ev: NostrEvent| {
                        show_reply_composer.set(false);
                        local_reply_delta.with_mut(|c| *c += 1);
                        if let Some(cb) = on_comment_cb {
                            cb.call(comment_ev);
                        }
                    },
                }
            }

            if *show_zap_modal.read() {
                ZapModal {
                    recipient_pubkey: author_pubkey.clone(),
                    recipient_name: display_name.clone(),
                    lud16: lud16.clone(),
                    lud06: lud06.clone(),
                    event_id: Some(event_id_hex.clone()),
                    on_close: move |_| show_zap_modal.set(false),
                }
            }

            if *show_share_modal.read() {
                ShareModal {
                    target: ShareTarget::event(&event_for_share, None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }

            {
                #[cfg(feature = "scripture")]
                if *show_verse_card.read() {
                    rsx! {
                        VerseCardModal {
                            verse_text: highlight.content.clone(),
                            reference: verse_card_ref.clone(),
                            initial_reflection: highlight.comment.clone(),
                            share_url: verse_card_url.clone(),
                            is_quran: verse_card_is_quran,
                            on_close: move |_| show_verse_card.set(false),
                        }
                    }
                } else {
                    rsx! {}
                }
                #[cfg(not(feature = "scripture"))]
                rsx! {}
            }
        }
    }
}

/// Get display info for non-scripture highlight sources.
/// Returns (icon, display_text, optional_url).
fn get_source_display(source: &HighlightSource) -> Option<(&'static str, String, Option<String>)> {
    match source {
        HighlightSource::Url(url) => {
            let display = url
                .replace("https://", "")
                .replace("http://", "")
                .split('/')
                .next()
                .unwrap_or(url)
                .to_string();
            let href = if is_valid_http_url(url) {
                Some(url.clone())
            } else {
                None
            };
            Some(("🔗", display, href))
        }
        HighlightSource::Article { .. } => Some(("📄", "Nostr article".to_string(), None)),
        HighlightSource::Event { event_id, .. } => {
            let short_id = if event_id.len() > 12 {
                format!("{}...", &event_id[..12])
            } else {
                event_id.clone()
            };
            Some(("📝", format!("Event {}", short_id), None))
        }
        HighlightSource::Unknown => None,
    }
}

/// Skeleton loader for HighlightCard
#[component]
pub fn HighlightCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-xl border border-border shadow-xs p-4 animate-pulse space-y-3",
            div { class: "flex items-center gap-3",
                div { class: "w-8 h-8 rounded-full bg-muted" }
                div { class: "space-y-1.5 flex-1",
                    div { class: "h-3.5 bg-muted rounded w-28" }
                    div { class: "h-2.5 bg-muted rounded w-16" }
                }
            }
            div { class: "border-l-4 border-muted pl-4 space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-5/6" }
                div { class: "h-4 bg-muted rounded w-4/6" }
            }
            div { class: "flex items-center gap-4 pt-2 border-t border-border/50",
                div { class: "h-4 bg-muted rounded w-10" }
                div { class: "h-4 bg-muted rounded w-10" }
                div { class: "h-4 bg-muted rounded w-10" }
            }
        }
    }
}
