//! Highlight Card Component (NIP-84 · Kind 9802)
//!
//! Rich interactive display card for a Kind 9802 highlight event with:
//! - Memoized trusted parsing (zero per-render Schnorr signature verification)
//! - `NoteFollowReportBanner`, `AuthorHeader`, and quiet `WotAuthorCue`
//! - Smart context windowing (`HighlightQuote`) & NIP-32 ribbon color styling
//! - Resolved, clickable source attribution across Nostr Articles/Wiki/Publications/Notes,
//!   Web URLs (W3C `#:~:text=…` scroll-to-passage + site hub links), NIP-73 Works (ISBN/DOI/ISAN/Podcast),
//!   and Bible/Quran scripture deep links
//! - Full Nostr social bar: reactions (NIP-25), comments (NIP-22), zaps (NIP-57),
//!   share/quote, bookmarks (NIP-51), NBIP-01 `PinSaveButton`, `QuickAiDrawer`, and NIP-56/NIP-09 actions
use crate::components::icons::{
    BibleIcon, BookClosedIcon, BookIcon, BookmarkIcon, CopyIcon, ExternalLinkIcon, FileTextIcon,
    GlobeIcon, LinkIcon, MapPinIcon, MessageCircleIcon, PodcastIcon,
    QuranIcon, ShareIcon, TrashIcon, VideoIcon, ZapFilledIcon, ZapOutlineIcon,
};
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
#[cfg(feature = "scripture")]
use crate::components::icons::{BookOpenIcon, ImageAltIcon};
#[cfg(feature = "scripture")]
use nostrblue_shared_ui::ports::VerseCardModal;
use crate::components::{
    ActionMenuPanel, ActionMenuTrigger, AuthorHeader, ConfirmModal, NoteFollowReportBanner,
    PinSaveButton, ReactionButton, ReplyComposer, ReportModal, SensitiveContent, ShareModal,
    ShareTarget, WotAuthorCue, ZapModal,
};
use crate::hooks::{format_count, get_global_interaction, use_author_metadata, use_reaction};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::bookmarks;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{BoardDomainId, PinContentType, PinReference};
use crate::utils::format_sats_compact;
use crate::utils::nip36;
use crate::utils::nip84::{self, HighlightColor, HighlightSource, ScriptureHighlightRef};
use crate::utils::nips::nip19_urls::{note_route_id_with_kind, profile_route_id};
use crate::utils::{format_relative_time_or, is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::{Event as NostrEvent, IntoEventBuilder};
use nostr::nips::nip09::EventDeletionRequest;
use nostr::nips::nip19::{Nip19Coordinate, Nip19Event, ToBech32};
use nostr_sdk::prelude::{Coordinate, EventId, Kind, PublicKey, RelayUrl, Tag};
use nostrblue_protocol::nip84_display::{
    build_text_fragment_url, clean_tracking_params, singular_kind_label, site_from_url,
    title_from_slug, title_from_url, HighlightQuote, Nip73ExternalWork,
};
use std::time::Duration;

/// Structural hashtags omitted from the decorative mood pill row.
const STRUCTURAL_TAGS: &[&str] = &["bible", "quran", "scripture", "faith", "highlight"];

/// Props for the HighlightCard component.
#[derive(Props, Clone, PartialEq)]
pub struct HighlightCardProps {
    /// The Kind 9802 highlight event.
    pub event: NostrEvent,
    /// When true (e.g. inside VerseSocialSheet), hides the redundant source footer.
    #[props(default = false)]
    pub compact_context: bool,
    /// Show quiet WoT micro-cue for non-followed trusted authors on open discovery feeds.
    #[props(default = false)]
    pub show_wot_cue: bool,
    /// Render follow-authored NIP-56 report warning banner (set false when parent wrapper renders it).
    #[props(default = true)]
    pub show_report_banner: bool,
    /// Optional authoritative reply count (e.g. from HighlightViewer's comment thread).
    #[props(default = None)]
    pub replies_count: Option<usize>,
    /// Optional callback when the user publishes a NIP-22 reply from this card.
    #[props(default = None)]
    pub on_comment_created: Option<EventHandler<NostrEvent>>,
    /// Optional callback when the author deletes this highlight (NIP-09).
    #[props(default = None)]
    pub on_deleted: Option<EventHandler<String>>,
}

/// Interactive card for a Kind 9802 highlight event.
#[component]
pub fn HighlightCard(props: HighlightCardProps) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(props.event.clone());
    // Trusted parse (event already verified by nostr-sdk at ingress) — avoids running
    // Schnorr signature verification on every reactive re-render.
    let parsed_highlight = nip84::parse_highlight_trusted(&props.event);
    let is_hidden = crate::stores::social::content_policy::is_hidden(&visibility.read());

    let event_id_hex = props.event.id.to_hex();
    let author_pubkey = parsed_highlight
        .as_ref()
        .map(|h| h.pubkey.clone())
        .unwrap_or_else(|| props.event.pubkey.to_hex());
    let author_metadata = use_author_metadata(if parsed_highlight.is_some() && !is_hidden {
        author_pubkey.clone()
    } else {
        String::new()
    });
    let toast = consume_toast();
    let nav = use_navigator();

    let counts = get_global_interaction(&event_id_hex);
    let reaction = use_reaction(
        event_id_hex.clone(),
        author_pubkey.clone(),
        counts.as_ref(),
    );

    let mut local_reply_delta = use_signal(|| 0usize);
    let mut show_reply_composer = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_action_menu = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);
    #[cfg(feature = "scripture")]
    let mut show_verse_card = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);

    let Some(highlight) = parsed_highlight else {
        return rsx! {};
    };
    if is_hidden {
        return rsx! {};
    }

    let created_at = highlight.created_at;
    let timestamp = format_relative_time_or(created_at, "Unknown");
    let has_signer = *HAS_SIGNER.read();
    let is_own = crate::stores::auth_store::get_pubkey()
        .as_deref()
        .is_some_and(|me| me.eq_ignore_ascii_case(&author_pubkey));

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
    let is_bookmarked = bookmarks::is_bookmarked(&event_id_hex);

    let effective_replies = props.replies_count.unwrap_or_else(|| {
        counts.as_ref().map(|c| c.replies).unwrap_or(0) + *local_reply_delta.read()
    });
    let zap_sats = counts.as_ref().map(|c| c.zap_amount_sats).unwrap_or(0);
    let is_zapped = counts
        .as_ref()
        .and_then(|c| c.user_zapped)
        .unwrap_or(false);

    let content_warning = nip36::get_content_warning(&props.event.tags);
    let ribbon_color = highlight.color.unwrap_or(HighlightColor::Gold);
    let has_explicit_color = highlight.color.is_some() || highlight.scripture_ref.is_some();
    let border_class = if has_explicit_color {
        ribbon_color.border_class()
    } else {
        "border-amber-400 dark:border-amber-400"
    };

    // Smart context windowing: locate highlight inside surrounding paragraph when applicable.
    let quote_window = HighlightQuote::of(
        &highlight.content,
        highlight.context.as_deref(),
        None,
    );
    let context_is_citation =
        quote_window.marked.is_none() && highlight.context.as_deref().is_some_and(|c| !c.trim().is_empty());

    let mood_tags: Vec<String> = highlight
        .hashtags
        .iter()
        .filter(|t| !STRUCTURAL_TAGS.contains(&t.as_str()))
        .take(5)
        .cloned()
        .collect();

    let viewer_route = Route::AddressViewer {
        address: note_route_id_with_kind(
            &event_id_hex,
            Some(&author_pubkey),
            Some(props.event.kind),
        ),
    };
    let viewer_route_click = viewer_route.clone();

    let event_id_bookmark = event_id_hex.clone();
    let event_id_delete = event_id_hex.clone();
    let event_for_reply = props.event.clone();
    let event_for_share = props.event.clone();
    let on_comment_cb = props.on_comment_created;
    let on_deleted_cb = props.on_deleted;

    let tradition_badge = highlight.scripture_ref.as_ref().map(|sref| match sref {
        ScriptureHighlightRef::Bible { .. } => ("Bible", true),
        ScriptureHighlightRef::Quran { .. } => ("Quran", false),
    });

    // Primary attributed author (NIP-84 `p` tag with `"author"` role, or fallback from `a`-tag coordinate).
    let attributed_author_pk: Option<String> = highlight.authors.first().cloned().or_else(|| {
        if let HighlightSource::Article { coordinate, .. } = &highlight.source {
            coordinate.split(':').nth(1).map(|s| s.to_string())
        } else {
            None
        }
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
                    .unwrap_or_else(|| {
                        nostrblue_core::route_paths::DEFAULT_BIBLE_TRANSLATION.to_string()
                    });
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
                .unwrap_or(nostrblue_core::route_paths::DEFAULT_BIBLE_TRANSLATION);
            (
                Some(nostrblue_core::route_paths::get_nostr_blue_bible_verse_url(
                    trans,
                    book,
                    *chapter,
                    verses.first().copied(),
                )),
                false,
            )
        }
        Some(ScriptureHighlightRef::Quran { surah, ayahs, .. }) => (
            Some(nostrblue_core::route_paths::get_nostr_blue_quran_faith_url(
                *surah,
                ayahs.first().copied(),
            )),
            true,
        ),
        None => (None, false),
    };

    // Pinboard request metadata
    let pin_title = highlight
        .content
        .chars()
        .take(96)
        .collect::<String>();

    // AI Handoff metadata
    #[cfg(feature = "ai_chat")]
    let ai_payload = {
        use crate::stores::ui::ai_chat_seed_store::{AiContextKind, AiContextPayload, AiQuickPrompt};
        let excerpt: String = highlight.content.chars().take(260).collect();
        let mut sys = format!(
            "The user is inspecting a NIP-84 Nostr highlight (event {}).\nHighlighted passage:\n\"{}\"",
            event_id_hex, highlight.content
        );
        if let Some(ref ctx) = highlight.context {
            sys.push_str(&format!("\nContext/Reference: {ctx}"));
        }
        if let Some(ref cmt) = highlight.comment {
            sys.push_str(&format!("\nHighlighter's commentary: {cmt}"));
        }
        if let HighlightSource::Url(ref u) = highlight.source {
            sys.push_str(&format!("\nSource URL: {u}"));
        }
        AiContextPayload {
            kind: AiContextKind::Highlight,
            title: highlight
                .context
                .clone()
                .filter(|s| s.len() <= 80)
                .unwrap_or_else(|| format!("Highlight by {display_name}")),
            subtitle: Some(format!("Highlighted by {display_name}")),
            excerpt,
            system_context: sys,
            source_route: Some(viewer_route.clone()),
            suggested_prompts: vec![
                AiQuickPrompt::new(
                    "Explain passage",
                    "Explain the core idea and nuance of this highlighted passage clearly.",
                ),
                AiQuickPrompt::new(
                    "Key takeaways",
                    "Summarize the main takeaways and why a reader might highlight this.",
                ),
                AiQuickPrompt::new(
                    "Counterarguments",
                    "What are thoughtful counterarguments or alternative perspectives to this passage?",
                ),
            ],
            auto_prompt: None,
        }
    };

    let quote_for_copy = highlight.content.clone();
    let event_for_quote_nav = props.event.clone();

    rsx! {
        article {
            class: "bg-card rounded-2xl border border-border/60 shadow-xs hover:border-blue-500/40 transition-all p-4 cursor-pointer",
            "data-card-root": "true",
            "data-event-id": "{event_id_hex}",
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

            if props.show_report_banner {
                div { class: "empty:hidden mb-2",
                    NoteFollowReportBanner { event_id: event_id_hex.clone() }
                }
            }

            // Header: author + WoT cue + timestamp + scripture/color badge + overflow menu
            div { class: "mb-3",
                AuthorHeader {
                    pubkey: author_pubkey.clone(),
                    name: display_name.clone(),
                    picture: profile_picture.clone(),
                    avatar_class: "w-8 h-8 rounded-full".to_string(),
                    disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                    subtitle: Some(rsx! {
                        div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                            span { "{timestamp}" }
                            if props.show_wot_cue {
                                WotAuthorCue { author_pubkey: author_pubkey.clone() }
                            }
                        }
                    }),
                    div {
                        class: "flex items-center gap-1.5 shrink-0",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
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
                        div { class: "relative",
                            ActionMenuTrigger {
                                label: "Highlight options".to_string(),
                                is_open: show_action_menu,
                                class: Some("p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer".to_string()),
                                icon_class: "w-4 h-4".to_string(),
                            }
                            if *show_action_menu.read() {
                                ActionMenuPanel {
                                    label: "Highlight options".to_string(),
                                    is_open: show_action_menu,
                                    class: Some("absolute right-0 top-full mt-1 bg-card border border-border rounded-xl shadow-xl py-1 min-w-[170px] z-50".to_string()),
                                    button {
                                        r#type: "button",
                                        class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 text-foreground cursor-pointer",
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            show_action_menu.set(false);
                                            let txt = quote_for_copy.clone();
                                            let toast_c = toast;
                                            spawn(async move {
                                                if copy_to_clipboard(&txt).await.is_ok() {
                                                    toast_c.success(
                                                        "Quote copied".to_string(),
                                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                                    );
                                                }
                                            });
                                        },
                                        CopyIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        span { "Copy quote" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 text-foreground cursor-pointer",
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            show_action_menu.set(false);
                                            let nevent = Nip19Event::new(event_for_quote_nav.id)
                                                .author(event_for_quote_nav.pubkey)
                                                .kind(event_for_quote_nav.kind);
                                            if let Ok(encoded) = nevent.to_bech32() {
                                                nav.push(Route::NoteNew {
                                                    quote: Some(encoded),
                                                });
                                            }
                                        },
                                        MessageCircleIcon { class: "w-4 h-4 text-muted-foreground".to_string(), filled: false }
                                        span { "Quote in note" }
                                    }
                                    {
                                        #[cfg(feature = "ai_chat")]
                                        {
                                            let payload = ai_payload.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 text-foreground cursor-pointer",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        show_action_menu.set(false);
                                                        crate::stores::ui::ai_chat_seed_store::open_quick_ai(payload.clone());
                                                    },
                                                    SparklesIcon { class: "w-4 h-4 text-blue-500".to_string() }
                                                    span { "Ask AI" }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "ai_chat"))]
                                        rsx! {}
                                    }
                                    if has_signer && !is_own {
                                        button {
                                            r#type: "button",
                                            class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 text-destructive cursor-pointer",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                show_action_menu.set(false);
                                                show_report_modal.set(true);
                                            },
                                            crate::components::icons::FlagIcon { class: "w-4 h-4".to_string() }
                                            span { "Report highlight" }
                                        }
                                    }
                                    if has_signer && is_own {
                                        button {
                                            r#type: "button",
                                            class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 text-destructive cursor-pointer",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                show_action_menu.set(false);
                                                show_delete_confirm.set(true);
                                            },
                                            TrashIcon { class: "w-4 h-4".to_string() }
                                            span { "Delete highlight" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Highlighted Passage Quote (with windowed surrounding context when present)
            div { class: "border-l-4 {border_class} pl-4 py-1 mb-3 rounded-r-md",
                {
                    let highlight_text = if let Some((start, end)) = quote_window.marked {
                        let lead = &quote_window.text[..start];
                        let marked = &quote_window.text[start..end];
                        let trail = &quote_window.text[end..];
                        let bg_cls = ribbon_color.ribbon_bg_class();
                        rsx! {
                            p { class: "nb-font-editorial text-[1.02rem] leading-relaxed whitespace-pre-wrap text-muted-foreground",
                                span { "{lead}" }
                                mark { class: "rounded-sm px-0.5 text-foreground font-medium {bg_cls}",
                                    "{marked}"
                                }
                                span { "{trail}" }
                            }
                        }
                    } else {
                        rsx! {
                            p { class: "nb-font-editorial text-foreground leading-relaxed text-[1.05rem] whitespace-pre-wrap",
                                "“{highlight.content}”"
                            }
                        }
                    };
                    if let Some(reason) = content_warning {
                        rsx! { SensitiveContent { reason, {highlight_text} } }
                    } else {
                        highlight_text
                    }
                }
                if context_is_citation
                    && let Some(ref ctx) = highlight.context
                    && (props.compact_context || highlight.scripture_ref.is_none())
                {
                    p { class: "text-xs font-medium text-muted-foreground mt-2",
                        "— {ctx}"
                    }
                }
            }

            // Personal Reflection / Commentary Callout
            if let Some(ref comment) = highlight.comment {
                if !comment.trim().is_empty() {
                    div { class: "mb-3 px-3.5 py-2.5 rounded-xl bg-muted/45 border border-border/60 text-sm text-foreground leading-relaxed whitespace-pre-wrap",
                        "{comment}"
                    }
                }
            }

            // Mood / Topic Hashtag Pills (clickable into /highlights?tag=...)
            if !mood_tags.is_empty() {
                div {
                    class: "flex flex-wrap gap-1.5 mb-3",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    for tag in mood_tags.iter() {
                        Link {
                            key: "{tag}",
                            to: Route::Highlights {
                                source: None,
                                tag: Some(tag.clone()),
                            },
                            class: "px-2 py-0.5 rounded-full bg-secondary/70 hover:bg-blue-500/12 hover:text-blue-500 text-muted-foreground text-[11px] font-medium transition",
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
                                    class: "inline-flex items-center gap-2 px-3 py-1.5 rounded-xl bg-secondary/50 hover:bg-secondary text-xs font-medium text-foreground transition max-w-full",
                                    BookOpenIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                    span { class: "truncate", "{label}" }
                                    span { class: "text-muted-foreground shrink-0", "· Read in Context" }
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

            // Rich Non-Scripture Source Attribution Row
            if !props.compact_context && highlight.scripture_ref.is_none() {
                HighlightSourceFooter {
                    source: highlight.source.clone(),
                    external_ids: highlight.external_ids.clone(),
                    highlight_quote: highlight.content.clone(),
                    attributed_author_pk,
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
                        class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 transition text-xs cursor-pointer",
                        title: "Reply to highlight",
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
                                "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-amber-500 hover:bg-amber-500/10 transition text-xs cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-muted-foreground hover:text-amber-500 hover:bg-amber-500/10 transition text-xs cursor-pointer"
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
                        class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition text-xs cursor-pointer",
                        title: "Share or quote highlight",
                        aria_label: "Share",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_share_modal.set(true);
                        },
                        ShareIcon { class: "w-4 h-4".to_string() }
                    }

                    // Contextual Ask AI trigger
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            let payload = ai_payload.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 transition text-xs cursor-pointer",
                                    title: "Ask AI about this highlight",
                                    aria_label: "Ask AI",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        crate::stores::ui::ai_chat_seed_store::open_quick_ai(payload.clone());
                                    },
                                    SparklesIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        rsx! {}
                    }

                    // Visual Verse Card (scripture highlights only)
                    {
                        #[cfg(feature = "scripture")]
                        if highlight.scripture_ref.is_some() {
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-muted-foreground hover:text-primary hover:bg-primary/10 transition text-xs cursor-pointer",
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

                // Right actions: Pin to Reading Collection (NBIP-01) + Bookmark
                div { class: "flex items-center gap-1",
                    PinSaveButton {
                        content_type: PinContentType::Text,
                        reference: PinReference::Event {
                            id: event_id_hex.clone(),
                            relay_hint: None,
                        },
                        title: Some(pin_title),
                        domain_preset: Some(BoardDomainId::Reading),
                        initial_tags: mood_tags.clone(),
                        icon_only: true,
                    }
                    button {
                        r#type: "button",
                        disabled: !has_signer || *is_bookmarking.read(),
                        class: if is_bookmarked {
                            "inline-flex items-center px-2 py-1.5 rounded-lg text-blue-500 hover:bg-blue-500/10 transition cursor-pointer"
                        } else {
                            "inline-flex items-center px-2 py-1.5 rounded-lg text-muted-foreground hover:text-blue-500 hover:bg-blue-500/10 transition disabled:opacity-40 cursor-pointer"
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

            // Modals (lazy-mounted)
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

            if *show_report_modal.read() {
                ReportModal {
                    event_id: event_id_hex.clone(),
                    author_pubkey: author_pubkey.clone(),
                    on_close: move |_| show_report_modal.set(false),
                }
            }

            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: "Delete Highlight".to_string(),
                    message: "Publish a NIP-09 deletion request for this highlight?".to_string(),
                    confirm_text: Some(if *is_deleting.read() {
                        "Deleting…".to_string()
                    } else {
                        "Delete".to_string()
                    }),
                    cancel_text: None,
                    on_confirm: move |_| {
                        if *is_deleting.peek() {
                            return;
                        }
                        let eid_hex = event_id_delete.clone();
                        let toast_c = toast;
                        is_deleting.set(true);
                        spawn(async move {
                            let res = match EventId::from_hex(&eid_hex) {
                                Ok(eid) => {
                                    let req = EventDeletionRequest::new()
                                        .id(eid)
                                        .reason("Deleted highlight");
                                    let builder = req.into_event_builder().tag(Tag::custom(
                                        "k",
                                        vec![nip84::highlight_kind().as_u16().to_string()],
                                    ));
                                    crate::stores::publish_queue::enqueue_builder(
                                        builder,
                                        crate::stores::publish_queue::types::QueueEventType::Other(
                                            "delete_highlight".to_string(),
                                        ),
                                    )
                                    .await
                                    .map(|_| ())
                                    .map_err(|e| e.to_string())
                                }
                                Err(e) => Err(e.to_string()),
                            };
                            is_deleting.set(false);
                            show_delete_confirm.set(false);
                            match res {
                                Ok(()) => {
                                    toast_c.success(
                                        "Highlight deleted".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                    if let Some(cb) = on_deleted_cb {
                                        cb.call(eid_hex);
                                    }
                                }
                                Err(err) => {
                                    toast_c.error(
                                        "Delete failed".to_string(),
                                        ToastOptions::new()
                                            .description(err)
                                            .duration(Duration::from_secs(3)),
                                    );
                                }
                            }
                        });
                    },
                    on_cancel: move |_| show_delete_confirm.set(false),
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

/// Clickable NIP-84 attributed author name chip.
#[component]
fn AttributedAuthorLink(pubkey: String) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let route = Route::AddressViewer {
        address: profile_route_id(&pubkey),
    };
    rsx! {
        Link {
            to: route,
            class: "text-foreground/85 hover:text-blue-500 hover:underline font-medium truncate max-w-[160px]",
            "{name}"
        }
    }
}

/// Rich, resolved source attribution footer for non-scripture highlights.
#[component]
fn HighlightSourceFooter(
    source: HighlightSource,
    external_ids: Vec<String>,
    highlight_quote: String,
    attributed_author_pk: Option<String>,
) -> Element {
    match source {
        HighlightSource::Article {
            coordinate,
            relay_hint,
        } => {
            let parts: Vec<&str> = coordinate.splitn(3, ':').collect();
            let kind_num = parts.first().and_then(|s| s.parse::<u16>().ok());
            let pk_opt = parts.get(1).and_then(|s| PublicKey::from_hex(s).ok());
            let d_tag = parts.get(2).copied().unwrap_or("");

            // O(1) reactive lookup in event_cache for the actual title tag
            let cached_title = kind_num.zip(pk_opt).and_then(|(k, pk)| {
                let key = CoordinateKey::new(k, pk, d_tag);
                event_cache::get_addressable(&key).and_then(|ent| {
                    crate::utils::event::tag_value(&ent.event, "title")
                        .or_else(|| crate::utils::event::tag_value(&ent.event, "subject"))
                        .filter(|s| !s.trim().is_empty())
                })
            });

            let slug_title = title_from_slug(d_tag);
            let kind_label = kind_num.map(singular_kind_label).unwrap_or("Article");
            let title = cached_title
                .or(slug_title)
                .unwrap_or_else(|| kind_label.to_string());
            let show_kind_byline = title != kind_label;

            let naddr_route = kind_num.zip(pk_opt).and_then(|(k, pk)| {
                let coord = Coordinate::new(Kind::from(k), pk).identifier(d_tag);
                let relays: Vec<RelayUrl> = relay_hint
                    .as_deref()
                    .and_then(|r| RelayUrl::parse(r).ok())
                    .into_iter()
                    .collect();
                Nip19Coordinate::new(coord, relays)
                    .to_bech32()
                    .ok()
                    .map(|addr| Route::AddressViewer { address: addr })
            });

            rsx! {
                div {
                    class: "mb-3 px-3 py-2 rounded-xl bg-secondary/35 border border-border/50 flex items-start gap-2.5",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    div { class: "mt-0.5 text-muted-foreground shrink-0",
                        match kind_num {
                            Some(30818 | 30040 | 30041) => rsx! { BookClosedIcon { class: "w-4 h-4".to_string() } },
                            _ => rsx! { FileTextIcon { class: "w-4 h-4".to_string() } },
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        if let Some(route) = naddr_route {
                            Link {
                                to: route,
                                class: "text-xs font-semibold text-foreground hover:text-blue-500 transition line-clamp-1 block",
                                "{title}"
                            }
                        } else {
                            div { class: "text-xs font-semibold text-foreground line-clamp-1", "{title}" }
                        }
                        div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground mt-0.5",
                            if show_kind_byline {
                                span { "{kind_label}" }
                            }
                            if let Some(ref pk) = attributed_author_pk {
                                if show_kind_byline {
                                    span { "·" }
                                }
                                AttributedAuthorLink { pubkey: pk.clone() }
                            }
                        }
                    }
                }
            }
        }
        HighlightSource::Event {
            event_id,
            relay_hint,
        } => {
            let parsed_id = EventId::from_hex(&event_id).ok();
            let cached = parsed_id.and_then(|eid| event_cache::get_note(&eid));
            let kind_num = cached.as_ref().map(|e| e.event.kind.as_u16());
            let kind_label = kind_num.map(singular_kind_label).unwrap_or("Nostr Note");
            let cached_title = cached.as_ref().and_then(|e| {
                crate::utils::event::tag_value(&e.event, "title")
                    .or_else(|| crate::utils::event::tag_value(&e.event, "subject"))
                    .filter(|s| !s.trim().is_empty())
            });
            let resolved_author = attributed_author_pk
                .or_else(|| cached.as_ref().map(|e| e.event.pubkey.to_hex()));

            let title = cached_title.unwrap_or_else(|| kind_label.to_string());
            let show_kind = title != kind_label;

            let event_route = parsed_id.and_then(|eid| {
                let mut nevent = Nip19Event::new(eid);
                if let Some(ref c) = cached {
                    nevent = nevent.author(c.event.pubkey).kind(c.event.kind);
                }
                if let Some(r) = relay_hint.as_deref().and_then(|u| RelayUrl::parse(u).ok()) {
                    nevent = nevent.relays(vec![r]);
                }
                nevent
                    .to_bech32()
                    .ok()
                    .map(|addr| Route::AddressViewer { address: addr })
            });

            rsx! {
                div {
                    class: "mb-3 px-3 py-2 rounded-xl bg-secondary/35 border border-border/50 flex items-center gap-2.5",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    FileTextIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                    div { class: "flex-1 min-w-0 flex flex-wrap items-center gap-1.5 text-xs",
                        if let Some(route) = event_route {
                            Link {
                                to: route,
                                class: "font-semibold text-foreground hover:text-blue-500 transition truncate max-w-[260px]",
                                "{title}"
                            }
                        } else {
                            span { class: "font-semibold text-foreground truncate", "{title}" }
                        }
                        if show_kind {
                            span { class: "text-[11px] text-muted-foreground", "· {kind_label}" }
                        }
                        if let Some(ref pk) = resolved_author {
                            span { class: "text-[11px] text-muted-foreground", "·" }
                            span { class: "text-[11px]", AttributedAuthorLink { pubkey: pk.clone() } }
                        }
                    }
                }
            }
        }
        HighlightSource::Url(url) => {
            if !is_valid_http_url(&url) {
                return rsx! {
                    div {
                        class: "mb-3 px-3 py-2 rounded-xl bg-secondary/35 border border-border/50 flex items-center gap-2 text-xs text-muted-foreground",
                        LinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "truncate", "{url}" }
                    }
                };
            }
            let site = site_from_url(&url);
            let slug_title = title_from_url(&url);
            let title = slug_title
                .clone()
                .or_else(|| site.clone())
                .unwrap_or_else(|| url.clone());
            let site_byline = site.filter(|s| s != &title);
            let cleaned_url = clean_tracking_params(&url);
            let passage_href = build_text_fragment_url(&url, &highlight_quote, None, None);

            rsx! {
                div {
                    class: "mb-3 px-3 py-2 rounded-xl bg-secondary/35 border border-border/50 flex items-start gap-2.5",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    GlobeIcon { class: "w-4 h-4 text-muted-foreground mt-0.5 shrink-0".to_string() }
                    div { class: "flex-1 min-w-0",
                        a {
                            href: "{passage_href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "inline-flex items-center gap-1.5 text-xs font-semibold text-foreground hover:text-blue-500 transition max-w-full",
                            span { class: "truncate", "{title}" }
                            ExternalLinkIcon { class: "w-3 h-3 shrink-0 opacity-65".to_string() }
                        }
                        div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground mt-0.5",
                            if let Some(ref site_lbl) = site_byline {
                                Link {
                                    to: Route::Highlights {
                                        source: Some(cleaned_url.clone()),
                                        tag: None,
                                    },
                                    title: "Browse all Nostr highlights from this page",
                                    class: "hover:text-blue-500 hover:underline truncate max-w-[200px]",
                                    "{site_lbl}"
                                }
                            } else {
                                Link {
                                    to: Route::Highlights {
                                        source: Some(cleaned_url.clone()),
                                        tag: None,
                                    },
                                    title: "Browse all Nostr highlights from this page",
                                    class: "hover:text-blue-500 hover:underline",
                                    "All highlights for this page"
                                }
                            }
                            if let Some(ref pk) = attributed_author_pk {
                                span { "·" }
                                AttributedAuthorLink { pubkey: pk.clone() }
                            }
                        }
                    }
                }
            }
        }
        HighlightSource::Unknown => {
            // Check NIP-73 external work identifiers (`isbn:`, `doi:`, `isan:`, `podcast:`, `geo:`, `https://`)
            let work = external_ids
                .iter()
                .find_map(|raw| Nip73ExternalWork::parse(raw));
            if let Some(work) = work {
                let title = work.display_title();
                let kind_label = work.kind_label();
                let href = work.external_href();
                rsx! {
                    div {
                        class: "mb-3 px-3 py-2 rounded-xl bg-secondary/35 border border-border/50 flex items-start gap-2.5",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        div { class: "mt-0.5 text-muted-foreground shrink-0",
                            match &work {
                                Nip73ExternalWork::Book { .. } => rsx! { BookIcon { class: "w-4 h-4".to_string() } },
                                Nip73ExternalWork::Paper { .. } => rsx! { FileTextIcon { class: "w-4 h-4".to_string() } },
                                Nip73ExternalWork::Movie { .. } => rsx! { VideoIcon { class: "w-4 h-4".to_string() } },
                                Nip73ExternalWork::PodcastFeed { .. } | Nip73ExternalWork::PodcastEpisode { .. } => rsx! { PodcastIcon { class: "w-4 h-4".to_string() } },
                                Nip73ExternalWork::Geohash { .. } => rsx! { MapPinIcon { class: "w-4 h-4".to_string() } },
                                Nip73ExternalWork::Url { .. } => rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                            }
                        }
                        div { class: "flex-1 min-w-0",
                            if let Some(ref link) = href {
                                a {
                                    href: "{link}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-1.5 text-xs font-semibold text-foreground hover:text-blue-500 transition max-w-full",
                                    span { class: "truncate", "{title}" }
                                    ExternalLinkIcon { class: "w-3 h-3 shrink-0 opacity-65".to_string() }
                                }
                            } else {
                                div { class: "text-xs font-semibold text-foreground truncate", "{title}" }
                            }
                            div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground mt-0.5",
                                span { "{kind_label}" }
                                if let Some(ref pk) = attributed_author_pk {
                                    span { "·" }
                                    AttributedAuthorLink { pubkey: pk.clone() }
                                }
                            }
                        }
                    }
                }
            } else if let Some(ref pk) = attributed_author_pk {
                rsx! {
                    div {
                        class: "mb-3 flex items-center gap-1.5 text-xs text-muted-foreground",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        span { "By" }
                        AttributedAuthorLink { pubkey: pk.clone() }
                    }
                }
            } else {
                rsx! {}
            }
        }
    }
}

/// Skeleton loader for HighlightCard.
#[component]
pub fn HighlightCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-2xl border border-border/60 shadow-xs p-4 animate-pulse space-y-3",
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
            div { class: "h-9 bg-muted/60 rounded-xl w-full" }
            div { class: "flex items-center gap-4 pt-2 border-t border-border/50",
                div { class: "h-4 bg-muted rounded w-10" }
                div { class: "h-4 bg-muted rounded w-10" }
                div { class: "h-4 bg-muted rounded w-10" }
            }
        }
    }
}
