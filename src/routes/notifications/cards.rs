use super::grouping::{
    ActorSummary, NotificationDisplayItem, ProfileZapGroup, UnifiedMultiSet,
};
use super::NotificationType;
use crate::components::icons::{
    AlertTriangleIcon, AtSignIcon, AwardIcon, BitcoinIcon, BoltIcon, CalendarIcon, CheckIcon,
    ChevronDownIcon, ChevronUpIcon, CopyIcon, ExternalLinkIcon, GitMergeIcon, HeartIcon,
    HighlighterIcon, LockIcon, MessageCircleIcon, QuoteIcon, Repeat2Icon, ShieldIcon,
};
#[cfg(feature = "scruple")]
use crate::components::icons::ScrupleIcon;
#[cfg(feature = "bch")]
use crate::components::icons::BchIcon;
use crate::components::note_card::NoteFollowReportBanner;
use crate::components::{
    ArticleCard, NoteCard, PhotoCard, PollCard, UserAvatar, VideoCard, VoiceMessageCard,
    WotAuthorCue,
};
use crate::routes::Route;
use crate::services::payments::lnurl;
use crate::stores::{auth_store, notification_event_cache, profiles};
use crate::utils::format::{format_relative_time_or, truncate_pubkey};
use crate::utils::is_valid_http_url;
use crate::utils::nips::dip03;
use crate::utils::nips::nip57_verify::{self, ZapError, ZapExpectation};
use crate::utils::route_for_kind::content_label_for_event;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, Kind};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use std::collections::HashSet;
use std::rc::Rc;

fn route_for_event(event: &NostrEvent) -> Route {
    crate::utils::route_for_kind::route_for_event(event)
}

fn display_name_for_tracked(pubkey: &str, meta: Option<&nostr::nips::nip01::Metadata>) -> String {
    if pubkey.is_empty() {
        return "Anonymous".to_string();
    }
    if let Some(m) = meta {
        if let Some(dn) = m.display_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return dn.to_string();
        }
        if let Some(n) = m.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return n.to_string();
        }
    }
    truncate_pubkey(pubkey)
}

fn first_e_tag_validated(event: &NostrEvent) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| matches!(tag.kind(), "e" | "E"))
        .and_then(|tag| tag.content())
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .map(str::to_string)
}

fn extract_preview_thumbnail(event: &NostrEvent) -> Option<String> {
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let kind = slice.first().map(String::as_str).unwrap_or("");
        match kind {
            "image" | "thumb" => {
                if let Some(url) = slice.get(1)
                    && is_valid_http_url(url)
                {
                    return Some(url.clone());
                }
            }
            "imeta" => {
                for field in slice.iter().skip(1) {
                    if let Some(url) = field.strip_prefix("url ") {
                        let url = url.trim();
                        if is_valid_http_url(url) {
                            return Some(url.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_preview_text(event: &NostrEvent) -> String {
    if let Some(title) = event
        .tags
        .iter()
        .find(|t| t.kind() == "title")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return title.to_string();
    }
    let compact: String = event
        .content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !compact.is_empty() {
        return compact;
    }
    if let Some(alt) = event
        .tags
        .iter()
        .find(|t| t.kind() == "alt")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return alt.to_string();
    }
    format!("View {}", content_label_for_event(event))
}

fn summarize_actor_names(actors: &[ActorSummary]) -> String {
    let first_actor = actors.first();
    let second_actor = actors.get(1);
    let first_meta = first_actor
        .filter(|a| !a.pubkey.is_empty())
        .and_then(|a| profiles::get_profile_tracked(&a.pubkey));
    let second_meta = second_actor
        .filter(|a| !a.pubkey.is_empty())
        .and_then(|a| profiles::get_profile_tracked(&a.pubkey));
    let first_name = first_actor
        .map(|a| display_name_for_tracked(&a.pubkey, first_meta.as_ref()))
        .unwrap_or_else(|| "Someone".to_string());
    let second_name = second_actor
        .map(|a| display_name_for_tracked(&a.pubkey, second_meta.as_ref()));

    match (actors.len(), second_name) {
        (0, _) => "Someone".to_string(),
        (1, _) => first_name,
        (2, Some(second)) => format!("{first_name} and {second}"),
        (n, Some(second)) => {
            let others = n.saturating_sub(2);
            if others == 1 {
                format!("{first_name}, {second} and 1 other")
            } else {
                format!("{first_name}, {second} and {others} others")
            }
        }
        (n, None) => format!("{first_name} and {} others", n.saturating_sub(1)),
    }
}

/// Geometry-matched skeleton row for initial loading before frame-0 cache or
/// network events arrive.
#[component]
pub(super) fn NotificationCardSkeleton() -> Element {
    rsx! {
        div { class: "px-4 py-3.5 flex gap-3 animate-pulse",
            div { class: "w-9 h-9 rounded-full bg-muted shrink-0" }
            div { class: "flex-1 min-w-0 space-y-2.5",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "h-3.5 w-44 rounded bg-muted" }
                    div { class: "h-3 w-10 rounded bg-muted" }
                }
                div { class: "h-3 w-3/4 rounded bg-muted/80" }
                div { class: "h-14 w-full rounded-xl bg-muted/50 border border-border/40" }
            }
        }
    }
}

/// Compact clickable quoted preview for secondary engagement cards (Reactions,
/// Reposts, Zaps, Nutzaps, Highlights, Unified activity bundles) replacing
/// heavyweight nested full `EventCard`s.
#[component]
fn NotificationTargetPreview(event: NostrEvent) -> Element {
    let target_route = route_for_event(&event);
    let kind_label = content_label_for_event(&event);
    let excerpt = extract_preview_text(&event);
    let thumb = extract_preview_thumbnail(&event);
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "");

    rsx! {
        Link {
            to: target_route,
            class: "mt-2 flex items-start justify-between gap-3 rounded-xl border border-border/70 bg-muted/30 hover:bg-muted/55 px-3 py-2.5 transition-colors group",
            div { class: "min-w-0 flex-1 space-y-1",
                div { class: "flex items-center gap-1.5 text-[11px] text-muted-foreground",
                    span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-background/80 border border-border/60 font-medium text-foreground/80",
                        "{kind_label}"
                    }
                    if !rel_time.is_empty() {
                        span { "·" }
                        span { class: "tabular-nums", "{rel_time}" }
                    }
                }
                p { class: "text-xs sm:text-sm text-muted-foreground group-hover:text-foreground/90 line-clamp-2 break-words leading-relaxed transition-colors",
                    "{excerpt}"
                }
            }
            if let Some(url) = thumb {
                img {
                    src: "{url}",
                    alt: "{kind_label} preview",
                    loading: "lazy",
                    class: "w-12 h-12 rounded-lg object-cover shrink-0 border border-border/50 bg-muted",
                }
            }
        }
    }
}

#[component]
fn EventCard(
    event: NostrEvent,
    #[props(default = true)] collapsible: bool,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    match event.kind.as_u16() {
        20 => rsx! { PhotoCard { event } },
        21 | 22 | 34235 | 34236 => rsx! { VideoCard { event } },
        1222 | 1244 => rsx! { VoiceMessageCard { event } },
        1068 => rsx! { PollCard { event } },
        30023 => rsx! { ArticleCard { event } },
        _ => rsx! {
            NoteCard {
                event,
                collapsible,
                cached_muted_posts,
                cached_blocked_users,
                cached_muted_words,
            }
        },
    }
}

pub(super) fn render_notification_item(
    item: &NotificationDisplayItem,
    is_unread: bool,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let unread_class = if is_unread {
        "bg-blue-500/[0.045] border-l-2 border-l-blue-500"
    } else {
        "border-l-2 border-l-transparent"
    };
    let inner = match item {
        NotificationDisplayItem::Single(notif) => render_notification(
            notif,
            cached_muted_posts,
            cached_blocked_users,
            cached_muted_words,
        ),
        NotificationDisplayItem::UnifiedSet(group) => rsx! {
            UnifiedMultiSetCard {
                key: "{group.key}",
                group: group.clone(),
            }
        },
        NotificationDisplayItem::ProfileZapSet(group) => rsx! {
            ProfileZapSetCard {
                key: "{group.key}",
                group: group.clone(),
            }
        },
    };
    rsx! {
        div { class: "{unread_class} transition-colors",
            {inner}
        }
    }
}

fn render_notification(
    notification: &NotificationType,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    match notification {
        NotificationType::Mention(event) | NotificationType::Reply(event) => {
            let is_mention = matches!(notification, NotificationType::Mention(_));
            let is_nip22_comment = event.kind == Kind::Comment;
            let parent_kind_label = if is_nip22_comment {
                first_e_tag_validated(event)
                    .as_deref()
                    .and_then(notification_event_cache::get_cached_referenced_event_tracked)
                    .map(|p| content_label_for_event(&p).to_lowercase())
            } else {
                None
            };
            let action_label = if is_mention {
                "mentioned you".to_string()
            } else if is_nip22_comment {
                match parent_kind_label {
                    Some(lbl) => format!("commented on your {lbl}"),
                    None => "commented on your post".to_string(),
                }
            } else {
                "replied to you".to_string()
            };
            let author_pk = event.pubkey.to_hex();
            let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
            rsx! {
                div {
                    key: "{event.id}",
                    class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
                    div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-1.5 min-w-0",
                            if is_mention {
                                AtSignIcon { class: "w-3.5 h-3.5 text-violet-500 shrink-0".to_string() }
                            } else {
                                MessageCircleIcon { class: "w-3.5 h-3.5 text-blue-500 shrink-0".to_string() }
                            }
                            span { class: "font-medium truncate", "{action_label}" }
                            WotAuthorCue { author_pubkey: author_pk }
                        }
                        span { class: "text-[11px] tabular-nums shrink-0", "{rel_time}" }
                    }
                    NoteFollowReportBanner { event_id: event.id.to_hex() }
                    EventCard {
                        event: event.clone(),
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            }
        }
        NotificationType::Reaction(event) => rsx! {
            ReactionNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::Repost(event) => rsx! {
            RepostNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::Quote(event) => rsx! {
            QuoteNotification {
                key: "{event.id}",
                event: event.clone(),
                cached_muted_posts: cached_muted_posts.clone(),
                cached_blocked_users: cached_blocked_users.clone(),
                cached_muted_words: cached_muted_words.clone(),
            }
        },
        NotificationType::Zap(event) => rsx! {
            ZapNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::Bolt12Zap(event) => rsx! {
            Bolt12ZapNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::OnchainZap(event) => rsx! {
            OnchainZapNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        #[cfg(feature = "cashu")]
        NotificationType::Nutzap(event) => rsx! {
            NutzapNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        #[cfg(feature = "scruple")]
        NotificationType::ScrupleTip(event) => rsx! {
            ScrupleTipNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        #[cfg(feature = "bch")]
        NotificationType::BchTip(event) => rsx! {
            BchTipNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::BadgeAward(event) => rsx! {
            BadgeAwardNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::Highlight(event) => rsx! {
            HighlightNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::WikiMergeRequest(event) => rsx! {
            WikiMergeRequestNotification {
                key: "{event.id}",
                event: event.clone(),
            }
        },
        NotificationType::AttestationRequest(event) => {
            let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
            rsx! {
                div {
                    key: "{event.id}",
                    class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
                    div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-1.5",
                            ShieldIcon { class: "w-3.5 h-3.5 text-blue-500 shrink-0".to_string() }
                            span { class: "font-medium", "requested your attestation" }
                            WotAuthorCue { author_pubkey: event.pubkey.to_hex() }
                        }
                        span { class: "text-[11px] tabular-nums shrink-0", "{rel_time}" }
                    }
                    crate::components::attestations::AttestationInlineCard {
                        event: event.clone(),
                    }
                }
            }
        }
        NotificationType::EventInvite(event) => {
            let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
            rsx! {
                div {
                    key: "{event.id}",
                    class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
                    div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-1.5",
                            CalendarIcon { class: "w-3.5 h-3.5 text-sky-500 shrink-0".to_string() }
                            span { class: "font-medium", "invited you to an event" }
                            WotAuthorCue { author_pubkey: event.pubkey.to_hex() }
                        }
                        span { class: "text-[11px] tabular-nums shrink-0", "{rel_time}" }
                    }
                    if let Ok(cal) = crate::utils::nip52::parse_calendar_event(event) {
                        crate::components::calendar::CalendarEventEmbedCard {
                            event: cal,
                            compact: false,
                            show_rsvp_row: true,
                            show_save: true,
                        }
                    }
                }
            }
        }
        NotificationType::EventUpdate(event) => {
            let parsed = crate::utils::nip52::parse_calendar_event(event).ok();
            let is_cancelled = parsed.as_ref().is_some_and(|c| c.is_cancelled());
            let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
            rsx! {
                div {
                    key: "{event.id}",
                    class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
                    div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-1.5",
                            if is_cancelled {
                                AlertTriangleIcon { class: "w-3.5 h-3.5 text-destructive shrink-0".to_string() }
                                span { class: "text-destructive font-medium", "cancelled an event" }
                            } else {
                                CalendarIcon { class: "w-3.5 h-3.5 text-sky-500 shrink-0".to_string() }
                                span { class: "font-medium", "updated an event" }
                            }
                            WotAuthorCue { author_pubkey: event.pubkey.to_hex() }
                        }
                        span { class: "text-[11px] tabular-nums shrink-0", "{rel_time}" }
                    }
                    if let Some(cal) = parsed {
                        crate::components::calendar::CalendarEventEmbedCard {
                            event: cal,
                            compact: false,
                            show_rsvp_row: !is_cancelled,
                            show_save: true,
                        }
                    }
                }
            }
        }
        NotificationType::EventRsvp(event) => {
            let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
            rsx! {
                div {
                    key: "{event.id}",
                    class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
                    div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                        div { class: "flex items-center gap-1.5",
                            CalendarIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                            span { class: "font-medium", "RSVP'd to your event" }
                            WotAuthorCue { author_pubkey: event.pubkey.to_hex() }
                        }
                        span { class: "text-[11px] tabular-nums shrink-0", "{rel_time}" }
                    }
                    if let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(event) {
                        crate::components::calendar::CalendarRsvpCard { rsvp }
                    }
                }
            }
        }
    }
}

#[component]
fn ActorAvatarChip(actor: ActorSummary) -> Element {
    let pk = actor.pubkey.clone();
    let meta = if pk.is_empty() {
        None
    } else {
        profiles::get_profile_tracked(&pk)
    };
    let name = display_name_for_tracked(&pk, meta.as_ref());
    let picture = meta.as_ref().and_then(|m| m.picture.clone());
    if pk.is_empty() {
        rsx! {
            div {
                class: "w-7 h-7 rounded-full bg-muted border-2 border-background flex items-center justify-center text-[11px] font-bold text-muted-foreground",
                title: "Anonymous",
                "?"
            }
        }
    } else {
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&pk),
                },
                onclick: move |e: MouseEvent| e.stop_propagation(),
                title: "{name}",
                UserAvatar {
                    picture,
                    name,
                    class: "w-7 h-7 rounded-full border-2 border-background".to_string(),
                    disc_class: "bg-accent text-foreground text-[11px] font-bold".to_string(),
                    alt: "Actor avatar".to_string(),
                    author_pubkey: Some(pk),
                }
            }
        }
    }
}

#[component]
fn ExpandedActorChip(actor: ActorSummary, detail: String, accent_detail: bool) -> Element {
    let pk = actor.pubkey.clone();
    let meta = if pk.is_empty() {
        None
    } else {
        profiles::get_profile_tracked(&pk)
    };
    let name = display_name_for_tracked(&pk, meta.as_ref());
    let detail_cls = if accent_detail {
        "text-amber-600 dark:text-amber-400 font-semibold tabular-nums"
    } else {
        "text-muted-foreground"
    };
    rsx! {
        div { class: "inline-flex items-center gap-1.5 rounded-full bg-background border border-border/70 px-2.5 py-1 text-xs",
            if pk.is_empty() {
                span { class: "font-medium", "{name}" }
            } else {
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&pk),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    class: "font-medium hover:underline",
                    "{name}"
                }
                WotAuthorCue { author_pubkey: pk }
            }
            if let Some(ref emoji_url) = actor.custom_emoji_url {
                if is_valid_http_url(emoji_url) {
                    img {
                        src: "{emoji_url}",
                        alt: "{detail}",
                        class: "w-3.5 h-3.5 inline-block",
                    }
                }
            } else if !detail.is_empty() {
                span { class: "{detail_cls}", "{detail}" }
            }
        }
    }
}

/// Unified activity bundle card: combines Zaps/Nutzaps, Reposts, and Reactions
/// (or Calendar RSVPs) targeting the same post on the same local calendar day
/// under a single compact target preview.
#[component]
fn UnifiedMultiSetCard(group: UnifiedMultiSet) -> Element {
    let mut expanded = use_signal(|| false);
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    let actor_pubkeys: Vec<String> = group
        .unique_actors(12)
        .into_iter()
        .map(|a| a.pubkey)
        .filter(|pk| !pk.is_empty())
        .collect();
    use_effect(use_reactive!(|actor_pubkeys| {
        for pk in actor_pubkeys.iter() {
            if profiles::get_profile(pk).is_none() {
                profiles::queue_profile_request(pk.clone());
            }
        }
    }));

    let target_post = if group.is_calendar_rsvp {
        None
    } else {
        notification_event_cache::get_cached_referenced_event_tracked(&group.target_event_id)
    };
    if let Some(ref post) = target_post
        && !my_pk.is_empty()
        && post.pubkey.to_hex() != my_pk
    {
        return rsx! {};
    }

    let rsvp_target_event = if group.is_calendar_rsvp {
        crate::stores::calendar_store::get_event_tracked(&group.target_event_id)
    } else {
        None
    };

    let target_label = if let Some(ref cal) = rsvp_target_event {
        format!("\"{}\"", cal.title)
    } else if group.is_calendar_rsvp {
        "your event".to_string()
    } else if let Some(ref post) = target_post {
        format!("your {}", content_label_for_event(post).to_lowercase())
    } else {
        "your post".to_string()
    };

    let post_route = if let Some(ref cal) = rsvp_target_event {
        (!cal.naddr.is_empty()).then(|| Route::AddressViewer {
            address: cal.naddr.clone(),
        })
    } else {
        target_post.as_ref().map(route_for_event)
    };

    let total_entries = group.total_actor_count();
    let visible_avatars = group.unique_actors(7);
    let overflow_count = total_entries.saturating_sub(visible_avatars.len());
    let rel_time = format_relative_time_or(group.latest_timestamp, "just now");

    let unique_reaction_tokens: Vec<(String, Option<String>)> = {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for a in &group.reactions {
            if let Some(ref em) = a.emoji
                && em != "Like"
                && seen.insert(em.clone())
            {
                out.push((em.clone(), a.custom_emoji_url.clone()));
                if out.len() >= 4 {
                    break;
                }
            }
        }
        out
    };

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            // Top bar: stacked avatars + timestamp + View all disclosure
            div { class: "flex items-center justify-between gap-2 mb-2.5",
                div { class: "flex items-center gap-2 min-w-0",
                    div { class: "flex -space-x-2 overflow-hidden",
                        for (idx, actor) in visible_avatars.into_iter().enumerate() {
                            div { key: "uav-{idx}-{actor.pubkey}",
                                ActorAvatarChip { actor }
                            }
                        }
                        if overflow_count > 0 {
                            div { class: "w-7 h-7 rounded-full bg-muted border-2 border-background flex items-center justify-center text-[11px] font-semibold text-muted-foreground tabular-nums",
                                "+{overflow_count}"
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    span { class: "text-[11px] text-muted-foreground tabular-nums", "{rel_time}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground px-2 py-1 rounded-lg hover:bg-accent transition cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let cur = *expanded.peek();
                            expanded.set(!cur);
                        },
                        if *expanded.read() {
                            span { "Hide" }
                            ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                        } else {
                            span { "View all ({total_entries})" }
                            ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Semantic sub-rows (Zaps → Reposts → Reactions → Calendar RSVPs)
            div { class: "space-y-1.5 text-sm",
                if !group.zaps.is_empty() {
                    {
                        let summary = summarize_actor_names(&group.zaps);
                        rsx! {
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                BoltIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                span { class: "font-semibold", "{summary}" }
                                span { class: "text-muted-foreground", "zapped" }
                                TargetInlineLink {
                                    label: target_label.clone(),
                                    route: post_route.clone(),
                                    target_event_id: group.target_event_id.clone(),
                                    is_calendar: group.is_calendar_rsvp,
                                }
                                if group.total_zap_sats > 0 {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-xs font-semibold tabular-nums",
                                        "{format_sats_exact(group.total_zap_sats)} sats"
                                    }
                                }
                            }
                        }
                    }
                }
                if !group.reposts.is_empty() {
                    {
                        let summary = summarize_actor_names(&group.reposts);
                        rsx! {
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                Repeat2Icon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                span { class: "font-semibold", "{summary}" }
                                span { class: "text-muted-foreground", "reposted" }
                                TargetInlineLink {
                                    label: target_label.clone(),
                                    route: post_route.clone(),
                                    target_event_id: group.target_event_id.clone(),
                                    is_calendar: group.is_calendar_rsvp,
                                }
                            }
                        }
                    }
                }
                if !group.reactions.is_empty() {
                    {
                        let summary = summarize_actor_names(&group.reactions);
                        rsx! {
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                HeartIcon { class: "w-4 h-4 text-rose-500 shrink-0".to_string() }
                                span { class: "font-semibold", "{summary}" }
                                span { class: "text-muted-foreground", "reacted to" }
                                TargetInlineLink {
                                    label: target_label.clone(),
                                    route: post_route.clone(),
                                    target_event_id: group.target_event_id.clone(),
                                    is_calendar: group.is_calendar_rsvp,
                                }
                                for (idx, (em, url)) in unique_reaction_tokens.iter().enumerate() {
                                    span {
                                        key: "rx-{idx}",
                                        class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-muted/70 text-xs",
                                        if let Some(img_url) = url.as_ref().filter(|u| is_valid_http_url(u)) {
                                            img { src: "{img_url}", alt: "{em}", class: "w-3.5 h-3.5" }
                                        } else {
                                            "{em}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !group.rsvps.is_empty() {
                    {
                        let summary = summarize_actor_names(&group.rsvps);
                        rsx! {
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                CalendarIcon { class: "w-4 h-4 text-sky-500 shrink-0".to_string() }
                                span { class: "font-semibold", "{summary}" }
                                span { class: "text-muted-foreground", "RSVP'd to" }
                                TargetInlineLink {
                                    label: target_label.clone(),
                                    route: post_route.clone(),
                                    target_event_id: group.target_event_id.clone(),
                                    is_calendar: true,
                                }
                            }
                        }
                    }
                }
            }

            // Expanded actor chip tray grouped by bucket
            if *expanded.read() {
                div { class: "mt-2.5 space-y-2 rounded-xl bg-muted/40 border border-border/60 p-2.5",
                    if !group.zaps.is_empty() {
                        div { class: "flex flex-wrap items-center gap-1.5",
                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-amber-600 dark:text-amber-400 mr-1",
                                "Zaps"
                            }
                            for (idx, actor) in group.zaps.iter().enumerate() {
                                {
                                    let detail = match (actor.zap_sats, actor.is_nutzap) {
                                        (Some(s), true) => format!("{} sats · Cashu", format_sats_exact(s)),
                                        (Some(s), false) => format!("{} sats", format_sats_exact(s)),
                                        (None, true) => "Cashu".to_string(),
                                        (None, false) => String::new(),
                                    };
                                    rsx! {
                                        ExpandedActorChip {
                                            key: "ez-{idx}-{actor.pubkey}",
                                            actor: actor.clone(),
                                            detail,
                                            accent_detail: true,
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !group.reposts.is_empty() {
                        div { class: "flex flex-wrap items-center gap-1.5",
                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-emerald-600 dark:text-emerald-400 mr-1",
                                "Reposts"
                            }
                            for (idx, actor) in group.reposts.iter().enumerate() {
                                ExpandedActorChip {
                                    key: "er-{idx}-{actor.pubkey}",
                                    actor: actor.clone(),
                                    detail: String::new(),
                                    accent_detail: false,
                                }
                            }
                        }
                    }
                    if !group.reactions.is_empty() {
                        div { class: "flex flex-wrap items-center gap-1.5",
                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-rose-600 dark:text-rose-400 mr-1",
                                "Reactions"
                            }
                            for (idx, actor) in group.reactions.iter().enumerate() {
                                {
                                    let detail = actor
                                        .emoji
                                        .clone()
                                        .filter(|e| e != "Like")
                                        .unwrap_or_default();
                                    rsx! {
                                        ExpandedActorChip {
                                            key: "ex-{idx}-{actor.pubkey}",
                                            actor: actor.clone(),
                                            detail,
                                            accent_detail: false,
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !group.rsvps.is_empty() {
                        div { class: "flex flex-wrap items-center gap-1.5",
                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-sky-600 dark:text-sky-400 mr-1",
                                "RSVPs"
                            }
                            for (idx, actor) in group.rsvps.iter().enumerate() {
                                ExpandedActorChip {
                                    key: "ev-{idx}-{actor.pubkey}",
                                    actor: actor.clone(),
                                    detail: actor.emoji.clone().unwrap_or_default(),
                                    accent_detail: false,
                                }
                            }
                        }
                    }
                }
            }

            // Compact clickable target preview
            if let Some(post) = target_post {
                NotificationTargetPreview { event: post }
            }
        }
    }
}

#[component]
fn TargetInlineLink(
    label: String,
    route: Option<Route>,
    target_event_id: String,
    is_calendar: bool,
) -> Element {
    if let Some(r) = route {
        rsx! {
            Link {
                to: r,
                class: "text-muted-foreground hover:text-foreground hover:underline transition-colors",
                "{label}"
            }
        }
    } else if !is_calendar && nostr::event::EventId::from_hex(&target_event_id).is_ok() {
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id(&target_event_id, None),
                },
                class: "text-muted-foreground hover:text-foreground hover:underline transition-colors",
                "{label}"
            }
        }
    } else {
        rsx! {
            span { class: "text-muted-foreground", "{label}" }
        }
    }
}

#[component]
fn ProfileZapSetCard(group: ProfileZapGroup) -> Element {
    let mut expanded = use_signal(|| false);
    let actor_pubkeys: Vec<String> = group
        .actors
        .iter()
        .map(|a| a.pubkey.clone())
        .filter(|pk| !pk.is_empty())
        .collect();
    use_effect(use_reactive!(|actor_pubkeys| {
        for pk in actor_pubkeys.iter().take(12) {
            if profiles::get_profile(pk).is_none() {
                profiles::queue_profile_request(pk.clone());
            }
        }
    }));

    let summary = summarize_actor_names(&group.actors);
    let total_actors = group.actors.len();
    let visible_avatars = group.actors.iter().take(7).cloned().collect::<Vec<_>>();
    let overflow_count = total_actors.saturating_sub(7);
    let rel_time = format_relative_time_or(group.latest_timestamp, "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-center justify-between gap-2 mb-2",
                div { class: "flex items-center gap-2 min-w-0",
                    BoltIcon { class: "w-5 h-5 text-amber-500 shrink-0".to_string() }
                    div { class: "flex -space-x-2 overflow-hidden",
                        for (idx, actor) in visible_avatars.into_iter().enumerate() {
                            div { key: "pz-av-{idx}-{actor.pubkey}",
                                ActorAvatarChip { actor }
                            }
                        }
                        if overflow_count > 0 {
                            div { class: "w-7 h-7 rounded-full bg-muted border-2 border-background flex items-center justify-center text-[11px] font-semibold text-muted-foreground tabular-nums",
                                "+{overflow_count}"
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    span { class: "text-[11px] text-muted-foreground tabular-nums", "{rel_time}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground px-2 py-1 rounded-lg hover:bg-accent transition cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let cur = *expanded.peek();
                            expanded.set(!cur);
                        },
                        if *expanded.read() {
                            span { "Hide" }
                            ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                        } else {
                            span { "View all ({total_actors})" }
                            ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }
            div { class: "flex items-center gap-1.5 text-sm flex-wrap",
                span { class: "font-semibold", "{summary}" }
                span { class: "text-muted-foreground", "zapped your profile" }
                if group.total_zap_sats > 0 {
                    span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-xs font-semibold tabular-nums",
                        "{format_sats_exact(group.total_zap_sats)} sats"
                    }
                }
            }
            if *expanded.read() {
                div { class: "mt-2.5 flex flex-wrap gap-1.5 rounded-xl bg-muted/40 border border-border/60 p-2.5",
                    for (idx, actor) in group.actors.iter().enumerate() {
                        {
                            let detail = actor
                                .zap_sats
                                .map(|s| format!("{} sats", format_sats_exact(s)))
                                .unwrap_or_default();
                            rsx! {
                                ExpandedActorChip {
                                    key: "pz-exp-{idx}-{actor.pubkey}",
                                    actor: actor.clone(),
                                    detail,
                                    accent_detail: true,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ReactionNotification(event: NostrEvent) -> Element {
    let reactor_pubkey = event.pubkey.to_hex();
    let (reaction_label, custom_emoji_url) = super::grouping::extract_reaction_emoji(&event);
    let validated_reacted_eid = first_e_tag_validated(&event);
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    let meta = profiles::get_profile_tracked(&reactor_pubkey);
    let pk_for_queue = reactor_pubkey.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    let reacted_post = validated_reacted_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    if let Some(ref post) = reacted_post
        && !my_pk.is_empty()
        && post.pubkey.to_hex() != my_pk
    {
        return rsx! {};
    }

    let display_name = display_name_for_tracked(&reactor_pubkey, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let post_route = reacted_post.as_ref().map(route_for_event);
    let target_label = reacted_post
        .as_ref()
        .map(|p| format!("your {}", content_label_for_event(p).to_lowercase()))
        .unwrap_or_else(|| "your post".to_string());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&reactor_pubkey),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(reactor_pubkey.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        if let Some(emoji_url) = custom_emoji_url.as_ref().filter(|u| is_valid_http_url(u)) {
                            img {
                                src: "{emoji_url}",
                                alt: "{reaction_label}",
                                class: "w-5 h-5 inline-block shrink-0",
                            }
                        } else if reaction_label == "Like" {
                            HeartIcon { class: "w-4 h-4 text-rose-500 shrink-0".to_string() }
                        } else {
                            span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-muted text-xs font-medium",
                                "{reaction_label}"
                            }
                        }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&reactor_pubkey),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: reactor_pubkey.clone() }
                        span { class: "text-muted-foreground", "reacted to" }
                        TargetInlineLink {
                            label: target_label,
                            route: post_route,
                            target_event_id: validated_reacted_eid.unwrap_or_default(),
                            is_calendar: false,
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if let Some(post) = reacted_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
        }
    }
}

#[component]
fn RepostNotification(event: NostrEvent) -> Element {
    let reposter_pubkey = event.pubkey.to_hex();
    let validated_reposted_eid = first_e_tag_validated(&event);
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    let meta = profiles::get_profile_tracked(&reposter_pubkey);
    let pk_for_queue = reposter_pubkey.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    let reposted_post = validated_reposted_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    if let Some(ref post) = reposted_post
        && !my_pk.is_empty()
        && post.pubkey.to_hex() != my_pk
    {
        return rsx! {};
    }

    let display_name = display_name_for_tracked(&reposter_pubkey, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let post_route = reposted_post.as_ref().map(route_for_event);
    let target_label = reposted_post
        .as_ref()
        .map(|p| format!("your {}", content_label_for_event(p).to_lowercase()))
        .unwrap_or_else(|| "your post".to_string());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(reposter_pubkey.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        Repeat2Icon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: reposter_pubkey.clone() }
                        span { class: "text-muted-foreground", "reposted" }
                        TargetInlineLink {
                            label: target_label,
                            route: post_route,
                            target_event_id: validated_reposted_eid.unwrap_or_default(),
                            is_calendar: false,
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if let Some(post) = reposted_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
        }
    }
}

#[component]
fn ZapNotification(event: NostrEvent) -> Element {
    let _lnurl_keys = lnurl::LNURL_PUBKEY_VERSION();
    let my_pubkey = auth_store::get_pubkey()
        .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok());
    let expected = ZapExpectation {
        target_pubkey: my_pubkey.as_ref(),
        ..Default::default()
    };
    let verification = nip57_verify::verify_zap_receipt(&event, &expected);
    if let Err(ZapError::UnboundSigner) = &verification
        && let Some(recipient) = nip57_verify::zap_receipt_recipient(&event)
    {
        lnurl::request_lnurl_pubkey_resolution(&recipient);
    }
    let forged = matches!(&verification, Err(e) if *e != ZapError::UnboundSigner);
    let verified = verification.ok();
    let private_zap_resolved = use_signal(|| None::<dip03::DecryptedPrivateZap>);
    let private_zap_failed = use_signal(|| false);
    let zap_request_event = dip03::parse_description_event(&event);
    let anon_kind = zap_request_event
        .as_ref()
        .map(dip03::classify_anon)
        .unwrap_or(dip03::AnonKind::None);
    let is_private_zap = matches!(anon_kind, dip03::AnonKind::Private(_));
    let is_anonymous_zap = matches!(anon_kind, dip03::AnonKind::Anonymous);

    let zapper_pubkey = if is_private_zap || is_anonymous_zap {
        String::new()
    } else {
        verified
            .as_ref()
            .and_then(|zap| zap.sender)
            .map(|sender| sender.to_hex())
            .unwrap_or_default()
    };
    let zap_amount_sats = verified.as_ref().map(|zap| zap.amount_sats());
    let zap_comment = zap_request_event
        .as_ref()
        .map(|req| req.content.trim().to_string())
        .filter(|s| !s.is_empty() && !is_private_zap);
    let validated_zapped_eid = first_e_tag_validated(&event);
    let is_profile_zap = validated_zapped_eid.is_none();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    // DIP-03 private zap decryption (runs once per VERIFIED private zap card;
    // fail closed until NIP-57 receipt verification succeeds).
    {
        let is_verified_receipt = !forged && verified.is_some();
        let zap_request_for_decrypt = zap_request_event.clone();
        let mut resolved_sig = private_zap_resolved;
        let mut failed_sig = private_zap_failed;
        use_effect(use_reactive(&is_verified_receipt, move |is_verified_receipt| {
            if !is_verified_receipt {
                return;
            }
            let Some(zap_request) = zap_request_for_decrypt.clone() else {
                return;
            };
            if !matches!(dip03::classify_anon(&zap_request), dip03::AnonKind::Private(_)) {
                return;
            }
            if resolved_sig.peek().is_some() || *failed_sig.peek() {
                return;
            }
            spawn(async move {
                match dip03::decrypt_private_zap(&zap_request).await {
                    Ok(decrypted) => {
                        let sender_pubkey = decrypted.sender_pubkey.to_hex();
                        resolved_sig.set(Some(decrypted));
                        if profiles::get_profile(&sender_pubkey).is_none() {
                            profiles::queue_profile_request(sender_pubkey);
                        }
                    }
                    Err(e) => {
                        log::warn!("Failed to decrypt private zap: {}", e);
                        failed_sig.set(true);
                    }
                }
            });
        }));
    }

    let private_resolved = private_zap_resolved.read().is_some();
    let zapper_link_pubkey = private_zap_resolved
        .read()
        .as_ref()
        .map(|dec| dec.sender_pubkey.to_hex())
        .unwrap_or_else(|| zapper_pubkey.clone());

    let pk_for_queue = zapper_link_pubkey.clone();
    let fetch_zapper_profile = !forged && (!is_private_zap || private_resolved) && !is_anonymous_zap;
    use_effect(use_reactive!(|pk_for_queue, fetch_zapper_profile| {
        if fetch_zapper_profile
            && !pk_for_queue.is_empty()
            && profiles::get_profile(&pk_for_queue).is_none()
        {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    if forged {
        return rsx! {};
    }

    let zapped_post = validated_zapped_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    if let Some(ref post) = zapped_post
        && !my_pk.is_empty()
        && post.pubkey.to_hex() != my_pk
    {
        return rsx! {};
    }

    let meta = if zapper_link_pubkey.is_empty() {
        None
    } else {
        profiles::get_profile_tracked(&zapper_link_pubkey)
    };

    enum ZapperDisplay {
        Named,
        Anonymous,
        PendingPrivate,
    }
    let display_mode = if is_anonymous_zap || (is_private_zap && *private_zap_failed.read()) {
        ZapperDisplay::Anonymous
    } else if is_private_zap && !private_resolved {
        ZapperDisplay::PendingPrivate
    } else {
        ZapperDisplay::Named
    };

    let display_name = display_name_for_tracked(&zapper_link_pubkey, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let post_route = zapped_post.as_ref().map(route_for_event);
    let target_label = zapped_post
        .as_ref()
        .map(|p| format!("your {}", content_label_for_event(p).to_lowercase()))
        .unwrap_or_else(|| "your post".to_string());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    {
                        match display_mode {
                            ZapperDisplay::Named => rsx! {
                                Link {
                                    to: Route::AddressViewer {
                                        address: crate::utils::nips::nip19_urls::profile_route_id(&zapper_link_pubkey),
                                    },
                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                    UserAvatar {
                                        picture: avatar_picture,
                                        name: display_name.clone(),
                                        class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                        alt: display_name.clone(),
                                        author_pubkey: Some(zapper_link_pubkey.clone()),
                                    }
                                }
                            },
                            ZapperDisplay::PendingPrivate => rsx! {
                                div {
                                    class: "w-9 h-9 rounded-full bg-muted flex items-center justify-center shrink-0 text-muted-foreground",
                                    LockIcon { class: "w-4 h-4".to_string() }
                                }
                            },
                            ZapperDisplay::Anonymous => rsx! {
                                div {
                                    class: "w-9 h-9 rounded-full bg-muted flex items-center justify-center shrink-0 text-sm font-bold text-muted-foreground",
                                    "?"
                                }
                            },
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        BoltIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        {
                            match display_mode {
                                ZapperDisplay::Named => rsx! {
                                    Link {
                                        to: Route::AddressViewer {
                                            address: crate::utils::nips::nip19_urls::profile_route_id(&zapper_link_pubkey),
                                        },
                                        onclick: move |e: MouseEvent| e.stop_propagation(),
                                        class: "font-semibold hover:underline truncate",
                                        "{display_name}"
                                    }
                                    WotAuthorCue { author_pubkey: zapper_link_pubkey.clone() }
                                },
                                ZapperDisplay::PendingPrivate => rsx! {
                                    span { class: "font-semibold", "Private zap" }
                                    span {
                                        class: "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded-md bg-muted text-muted-foreground",
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        "Decrypting..."
                                    }
                                },
                                ZapperDisplay::Anonymous => rsx! {
                                    span { class: "font-semibold", "Anonymous" }
                                    if is_private_zap {
                                        span {
                                            class: "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded-md bg-muted text-muted-foreground",
                                            LockIcon { class: "w-3 h-3".to_string() }
                                            "Private"
                                        }
                                    }
                                },
                            }
                        }
                        span { class: "text-muted-foreground", "zapped" }
                        if is_profile_zap {
                            span { class: "text-muted-foreground", "you" }
                        } else {
                            TargetInlineLink {
                                label: target_label,
                                route: post_route,
                                target_event_id: validated_zapped_eid.unwrap_or_default(),
                                is_calendar: false,
                            }
                        }
                        if let Some(amount) = zap_amount_sats {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-xs font-semibold tabular-nums",
                                "{format_sats_exact(amount)} sats"
                            }
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if let Some(msg) = zap_comment {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-amber-500/50 pl-2.5",
                        "{msg}"
                    }
                }
            }
            if let Some(decrypted) = private_zap_resolved.read().as_ref()
                && let Some(message) = &decrypted.message
                && !message.trim().is_empty()
            {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-amber-500/50 pl-2.5",
                        "{message}"
                    }
                }
            }
            if !is_profile_zap
                && let Some(post) = zapped_post
            {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
        }
    }
}

#[cfg(feature = "cashu")]
#[component]
fn NutzapNotification(event: NostrEvent) -> Element {
    let sender_pk = event.pubkey.to_hex();
    let sats = super::loader::extract_nutzap_amount(&event);
    let validated_eid = first_e_tag_validated(&event);
    let meta = profiles::get_profile_tracked(&sender_pk);
    let pk_for_queue = sender_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));
    let target_post = validated_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    let display_name = display_name_for_tracked(&sender_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
    let comment = event.content.trim();

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(sender_pk.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        BoltIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: sender_pk.clone() }
                        span { class: "text-muted-foreground", "sent you a Nutzap" }
                        if let Some(amount) = sats {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-xs font-semibold tabular-nums",
                                "{format_sats_exact(amount)} sats"
                            }
                        } else {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-xs font-medium",
                                "Unverified"
                            }
                        }
                        span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium",
                            "Cashu"
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !comment.is_empty() {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-emerald-500/50 pl-2.5",
                        "{comment}"
                    }
                }
            }
            if let Some(post) = target_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
            div { class: "pl-11 mt-2",
                Link {
                    to: Route::WalletHub {
                        asset: Some("btc".to_string()),
                        wallet: Some("cashu".to_string()),
                        tab: None,
                        uri: None,
                    },
                    class: "inline-flex items-center gap-1.5 text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline",
                    "View in Wallet"
                }
            }
        }
    }
}

#[cfg(feature = "scruple")]
#[component]
fn ScrupleTipNotification(event: NostrEvent) -> Element {
    let _verified_ver = *crate::stores::scruple::VERIFIED_TIP_COMMITMENTS_VERSION.read();
    let mut redeem_state = use_signal(|| Option::<Result<String, String>>::None);
    let mut redeeming = use_signal(|| false);

    let sender_pk = event.pubkey.to_hex();
    let parsed_tip = nostrblue_protocol::scruple_tips::parse_tip_event(&event).ok();
    let raw_token_opt = parsed_tip.as_ref().map(|p| p.raw_token.clone());
    let already_redeemed = parsed_tip.as_ref().is_some_and(|p| {
        !p.token.notes.is_empty()
            && p.token.notes.iter().all(|n| {
                n.commitment(&p.token.fed_id)
                    .ok()
                    .is_some_and(|cm| crate::stores::scruple::is_tip_commitment_claimed(&cm))
            })
    });
    // Fail closed (`P0-8`): sum STRICTLY those note commitments that passed Mode-2 / local
    // federation verification — never `.any()` + `tally.total_grains` (prevents multi-note
    // amount spoofing by bundling 1 real note + 1 forged 1-XSL note).
    let grains: Option<u64> = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| crate::stores::scruple::peek_tip_config(&pk))
        .and_then(|cfg| {
            let (verified_grains, has_unverified) =
                super::loader::verified_scruple_tip_grains(&event, &cfg);
            if has_unverified {
                crate::stores::scruple::enqueue_mode2_tip_verification(&[(event.clone(), cfg)]);
            }
            (verified_grains > 0).then_some(verified_grains)
        });
    let validated_eid = first_e_tag_validated(&event);
    let meta = profiles::get_profile_tracked(&sender_pk);
    let pk_for_queue = sender_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));
    let target_post = validated_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    let display_name = display_name_for_tracked(&sender_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
    let comment = event.content.trim();

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(sender_pk.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        ScrupleIcon { class: "w-4 h-4 text-teal-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: sender_pk.clone() }
                        span { class: "text-muted-foreground", "sent you a Scruple tip" }
                        if let Some(g) = grains {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300 text-xs font-mono font-semibold tabular-nums",
                                "{nostrblue_protocol::scruple_tips::format_scruple_auto(g)}"
                            }
                        }
                        span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-teal-500/10 text-teal-700 dark:text-teal-300 text-[11px] font-medium",
                            "Scruple"
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !comment.is_empty() {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-teal-500/50 pl-2.5",
                        "{comment}"
                    }
                }
            }
            if let Some(post) = target_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
            {
                #[cfg(feature = "scruple")]
                {
                    let terms_ok = crate::stores::scruple::check_terms_accepted();
                    rsx! {
                        div { class: "pl-11 mt-2 flex flex-wrap items-center gap-2.5",
                            if already_redeemed && redeem_state.read().is_none() {
                                span { class: "text-[11px] font-medium text-emerald-600 dark:text-emerald-400",
                                    "✓ Redeemed in wallet"
                                }
                            } else if let Some(ref tok) = raw_token_opt && terms_ok && redeem_state.read().is_none() {
                                {
                                    let tok_clone = tok.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            disabled: *redeeming.read(),
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-teal-600 hover:bg-teal-700 text-white text-[11px] font-semibold transition cursor-pointer disabled:opacity-50",
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                let tok_inner = tok_clone.clone();
                                                redeeming.set(true);
                                                spawn(async move {
                                                    if !crate::stores::scruple::is_wallet_ready()
                                                        && let Err(err) = crate::stores::scruple::init_wallet().await
                                                    {
                                                        redeem_state.set(Some(Err(err)));
                                                        redeeming.set(false);
                                                        return;
                                                    }
                                                    match crate::stores::scruple::receive_ecash_token(&tok_inner).await {
                                                        Ok(note) => redeem_state.set(Some(Ok(format!(
                                                            "Redeemed {}!",
                                                            nostrblue_protocol::scruple_tips::format_scruple_auto(note.amount)
                                                        )))),
                                                        Err(err) => {
                                                            let low = err.to_ascii_lowercase();
                                                            if low.contains("already") {
                                                                redeem_state.set(Some(Ok("Already claimed in wallet".to_string())));
                                                            } else {
                                                                redeem_state.set(Some(Err(err)));
                                                            }
                                                        }
                                                    }
                                                    redeeming.set(false);
                                                });
                                            },
                                            if *redeeming.read() { "Redeeming…" } else { "Redeem to Wallet" }
                                        }
                                    }
                                }
                            }
                            if let Some(ref res) = *redeem_state.read() {
                                match res {
                                    Ok(ok) => rsx! {
                                        span { class: "text-[11px] font-medium text-emerald-600 dark:text-emerald-400", "{ok}" }
                                    },
                                    Err(err) => rsx! {
                                        span { class: "text-[11px] text-destructive", "{err}" }
                                    },
                                }
                            }
                            Link {
                                to: Route::WalletHub {
                                    asset: Some("xsl".to_string()),
                                    wallet: None,
                                    tab: None,
                                    uri: None,
                                },
                                class: "inline-flex items-center gap-1.5 text-xs font-medium text-teal-600 dark:text-teal-400 hover:underline",
                                "View in Wallet"
                            }
                        }
                    }
                }
                #[cfg(not(feature = "scruple"))]
                {
                    rsx! {}
                }
            }
        }
    }
}

#[cfg(feature = "bch")]
#[component]
fn BchTipNotification(event: NostrEvent) -> Element {
    let _verified_ver = *crate::stores::bch::VERIFIED_BCH_TIPS_VERSION.read();
    let parsed_tip = nostrblue_protocol::bch_tips::parse_bch_tip_event(&event).ok();
    let sender_pk = event.pubkey.to_hex();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    let verified_rec = parsed_tip.as_ref().and_then(|p| {
        crate::stores::bch::get_verified_bch_tip(&p.txid, &my_pk, p.target_event_id.as_deref())
    });
    let verified_sats = verified_rec.as_ref().map(|r| r.paid_sats);
    let txid_opt = parsed_tip.as_ref().map(|p| p.txid.clone());
    let comment = parsed_tip
        .as_ref()
        .map(|p| p.comment.trim().to_string())
        .unwrap_or_default();

    let validated_eid = first_e_tag_validated(&event);
    let meta = (!sender_pk.is_empty())
        .then(|| profiles::get_profile_tracked(&sender_pk))
        .flatten();
    let pk_for_queue = sender_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if !pk_for_queue.is_empty() && profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));
    let target_post = validated_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    let display_name = display_name_for_tracked(&sender_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
    let fiat_str = verified_sats.and_then(|s| {
        let cur = crate::stores::ui::settings_store::SETTINGS
            .read()
            .payments
            .display_currency
            .clone();
        let cur = if cur.trim().is_empty() { "USD" } else { cur.trim() };
        crate::services::payments::btc_price::bch_sats_to_fiat(s, cur)
            .map(|v| nostrblue_protocol::nip99_commerce::format_market_price_compact(v, cur))
    });
    let dsproof = parsed_tip.as_ref().is_some_and(|p| {
        crate::stores::bch::verifier::is_bch_tip_dsproof_flagged_tracked(&p.txid, &my_pk)
    });

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    if !sender_pk.is_empty() {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            UserAvatar {
                                picture: avatar_picture,
                                name: display_name.clone(),
                                class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                alt: display_name.clone(),
                                author_pubkey: Some(sender_pk.clone()),
                            }
                        }
                    } else {
                        div { class: "w-9 h-9 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                            BchIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        BchIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                        if !sender_pk.is_empty() {
                            Link {
                                to: Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                                },
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                class: "font-semibold hover:underline truncate",
                                "{display_name}"
                            }
                            WotAuthorCue { author_pubkey: sender_pk.clone() }
                        } else {
                            span { class: "font-semibold text-foreground", "Anonymous" }
                        }
                        span { class: "text-muted-foreground", "sent you a BCH tip" }
                        if let Some(sats) = verified_sats {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-xs font-mono font-semibold tabular-nums",
                                "{nostrblue_protocol::bch_tips::format_bch_auto(sats)}"
                            }
                        }
                        if let Some(ref fiat) = fiat_str {
                            span { class: "text-xs text-muted-foreground tabular-nums",
                                "(≈ {fiat})"
                            }
                        }
                        span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium",
                            "BCH"
                        }
                        if dsproof {
                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md bg-destructive/15 text-destructive text-[11px] font-semibold",
                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                "Double-Spend Warning"
                            }
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !comment.is_empty() {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-emerald-500/50 pl-2.5",
                        "{comment}"
                    }
                }
            }
            if let Some(post) = target_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
            div { class: "pl-11 mt-2 flex flex-wrap items-center gap-3 text-xs",
                Link {
                    to: Route::WalletHub {
                        asset: Some("bch".to_string()),
                        wallet: None,
                        tab: None,
                        uri: None,
                    },
                    class: "inline-flex items-center gap-1 font-medium text-emerald-600 dark:text-emerald-400 hover:underline",
                    "View in Wallet"
                }
                if let Some(ref txid) = txid_opt {
                    a {
                        href: "{nostrblue_protocol::bch_uri::explorer_tx_url(txid)}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        class: "inline-flex items-center gap-1 text-muted-foreground hover:text-foreground hover:underline",
                        "Explorer"
                        ExternalLinkIcon { class: "w-3 h-3".to_string() }
                    }
                }
            }
        }
    }
}

#[component]
fn Bolt12ZapNotification(event: NostrEvent) -> Element {
    let verified_res = nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(&event);
    let my_pk_hex = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default();
    let (payer_pk, is_bound, needs_offer_resolution) = match &verified_res {
        Ok(verified)
            if verified.offer_crypto_bound
                && !my_pk_hex.is_empty()
                && verified.recipient_pubkey.eq_ignore_ascii_case(&my_pk_hex) =>
        {
            let binding = crate::stores::bolt12_store::check_recipient_offer_binding_tracked(
                &my_pk_hex,
                &verified.offer,
            );
            let is_bound = binding == crate::stores::bolt12_store::Bolt12OfferBinding::Bound;
            let needs_resolution = !is_bound
                && crate::stores::bolt12_store::fresh_cached_bolt12_offers(&my_pk_hex).is_none();
            (
                verified.payer_pubkey.clone().unwrap_or_default(),
                is_bound,
                needs_resolution,
            )
        }
        _ => (String::new(), false, false),
    };

    let pk_for_queue = payer_pk.clone();
    let resolve_pk = my_pk_hex.clone();
    use_effect(use_reactive!(
        |(pk_for_queue, is_bound, resolve_pk, needs_offer_resolution)| {
            if needs_offer_resolution && !resolve_pk.is_empty() {
                crate::stores::bolt12_store::request_bolt12_offers_resolution(&resolve_pk);
            }
            if is_bound && !pk_for_queue.is_empty() && profiles::get_profile(&pk_for_queue).is_none()
            {
                profiles::queue_profile_request(pk_for_queue.clone());
            }
        }
    ));

    let Ok(verified) = verified_res else {
        return rsx! {};
    };
    if !is_bound {
        return rsx! {};
    }
    let is_anonymous = payer_pk.is_empty();
    let sats = verified.amount_msats / 1_000;
    let comment = verified.comment.trim().to_string();
    let validated_eid = verified
        .target_event_id
        .clone()
        .or_else(|| first_e_tag_validated(&event));

    let meta = (!is_anonymous)
        .then(|| profiles::get_profile_tracked(&payer_pk))
        .flatten();

    let target_post = validated_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    let post_route = target_post.as_ref().map(route_for_event);
    let target_label = target_post
        .as_ref()
        .map(|p| format!("your {}", content_label_for_event(p).to_lowercase()))
        .unwrap_or_else(|| "your post".to_string());
    let display_name = display_name_for_tracked(&payer_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    if !is_anonymous {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&payer_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            UserAvatar {
                                picture: avatar_picture,
                                name: display_name.clone(),
                                class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                alt: display_name.clone(),
                                author_pubkey: Some(payer_pk.clone()),
                            }
                        }
                    } else {
                        div { class: "w-9 h-9 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 flex items-center justify-center shrink-0",
                            BoltIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        BoltIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        if !is_anonymous {
                            Link {
                                to: Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&payer_pk),
                                },
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                class: "font-semibold hover:underline truncate",
                                "{display_name}"
                            }
                            WotAuthorCue { author_pubkey: payer_pk.clone() }
                        } else {
                            span { class: "font-semibold text-foreground", "Anonymous" }
                        }
                        if validated_eid.is_some() {
                            span { class: "text-muted-foreground", "zapped" }
                            TargetInlineLink {
                                label: target_label,
                                route: post_route,
                                target_event_id: validated_eid.clone().unwrap_or_default(),
                                is_calendar: false,
                            }
                        } else {
                            span { class: "text-muted-foreground", "zapped you" }
                        }
                        if sats > 0 {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-xs font-mono font-semibold tabular-nums",
                                "{format_sats_exact(sats)}"
                            }
                        }
                        span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-amber-500/10 text-amber-700 dark:text-amber-300 text-[11px] font-medium",
                            "BOLT12"
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !comment.is_empty() {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-amber-500/50 pl-2.5",
                        "{comment}"
                    }
                }
            }
            if let Some(post) = target_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
        }
    }
}

#[component]
fn OnchainZapNotification(event: NostrEvent) -> Element {
    let mut copied_txid = use_signal(|| false);
    let verified_opt = crate::services::aggregation::OnchainZapVerifier::peek_verified(&event);
    let confirmed_sender_pk = verified_opt
        .as_ref()
        .filter(|v| {
            matches!(
                v.status,
                crate::services::aggregation::OnchainZapStatus::Confirmed { .. }
            )
        })
        .map(|v| v.sender_pubkey.clone())
        .unwrap_or_default();
    let pk_for_queue = confirmed_sender_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if !pk_for_queue.is_empty() && profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    let Some(verified) = verified_opt else {
        return rsx! {};
    };
    let crate::services::aggregation::OnchainZapStatus::Confirmed {
        amount_sats,
        confirmations,
        ..
    } = verified.status
    else {
        return rsx! {};
    };

    let sender_pk = confirmed_sender_pk;
    let txid = verified.txid.clone();
    let txid_short = if txid.len() >= 16 {
        format!("{}…{}", &txid[..8], &txid[txid.len() - 8..])
    } else {
        txid.clone()
    };
    let comment = verified.comment.trim().to_string();
    let validated_eid = verified
        .target_event_id
        .clone()
        .or_else(|| first_e_tag_validated(&event));

    let meta = (!sender_pk.is_empty())
        .then(|| profiles::get_profile_tracked(&sender_pk))
        .flatten();

    let target_post = validated_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    let post_route = target_post.as_ref().map(route_for_event);
    let target_label = target_post
        .as_ref()
        .map(|p| format!("your {}", content_label_for_event(p).to_lowercase()))
        .unwrap_or_else(|| "your post".to_string());
    let display_name = display_name_for_tracked(&sender_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
    let txid_for_copy = txid.clone();

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(sender_pk.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        BitcoinIcon { class: "w-4 h-4 text-orange-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&sender_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: sender_pk.clone() }
                        if validated_eid.is_some() {
                            span { class: "text-muted-foreground", "zapped" }
                            TargetInlineLink {
                                label: target_label,
                                route: post_route,
                                target_event_id: validated_eid.clone().unwrap_or_default(),
                                is_calendar: false,
                            }
                        } else {
                            span { class: "text-muted-foreground", "zapped you" }
                        }
                        span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-orange-500/15 text-orange-700 dark:text-orange-300 text-xs font-mono font-semibold tabular-nums",
                            "{format_sats_exact(amount_sats)}"
                        }
                        span { class: "inline-flex items-center px-1.5 py-0.5 rounded-md bg-orange-500/10 text-orange-700 dark:text-orange-300 text-[11px] font-medium",
                            "On-Chain BTC"
                        }
                        span { class: "text-[11px] text-muted-foreground tabular-nums",
                            "{confirmations} conf"
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !comment.is_empty() {
                div { class: "pl-11 mt-1.5",
                    p { class: "text-sm text-foreground/90 border-l-2 border-orange-500/50 pl-2.5",
                        "{comment}"
                    }
                }
            }
            if let Some(post) = target_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
            div { class: "pl-11 mt-2 flex flex-wrap items-center gap-3 text-xs",
                button {
                    r#type: "button",
                    title: "Copy transaction ID",
                    class: "inline-flex items-center gap-1 font-mono text-[11px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let val = txid_for_copy.clone();
                        spawn(async move {
                            if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                copied_txid.set(true);
                                crate::platform::timer::sleep_ms(1_500).await;
                                copied_txid.set(false);
                            }
                        });
                    },
                    if *copied_txid.read() {
                        CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                        "Copied"
                    } else {
                        CopyIcon { class: "w-3 h-3".to_string() }
                        "tx {txid_short}"
                    }
                }
                a {
                    href: "{nostrblue_protocol::spark_uri::btc_explorer_tx_url(&txid)}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    class: "inline-flex items-center gap-1 text-muted-foreground hover:text-foreground hover:underline",
                    "Explorer"
                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                }
                {
                    #[cfg(all(
                        feature = "btc",
                        any(
                            feature = "cashu",
                            feature = "scruple",
                            feature = "bch",
                            feature = "spark"
                        )
                    ))]
                    {
                        rsx! {
                            Link {
                                to: Route::WalletHub {
                                    asset: Some("btc".to_string()),
                                    wallet: Some("onchain".to_string()),
                                    tab: None,
                                    uri: None,
                                },
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                class: "inline-flex items-center gap-1 font-medium text-orange-600 dark:text-orange-400 hover:underline",
                                "View in Wallet"
                            }
                        }
                    }
                    #[cfg(not(all(
                        feature = "btc",
                        any(
                            feature = "cashu",
                            feature = "scruple",
                            feature = "bch",
                            feature = "spark"
                        )
                    )))]
                    {
                        rsx! {}
                    }
                }
            }
        }
    }
}

#[component]
fn BadgeAwardNotification(event: NostrEvent) -> Element {
    let issuer_pk = event.pubkey.to_hex();
    let meta = profiles::get_profile_tracked(&issuer_pk);
    let pk_for_queue = issuer_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));
    let display_name = display_name_for_tracked(&issuer_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let parsed = crate::utils::nip58::parse_badge_award(&event).ok();
    let badge_slug = parsed
        .as_ref()
        .and_then(|a| a.definition_coordinate.split(':').nth(2))
        .filter(|s| !s.is_empty())
        .map(|s| s.replace(['-', '_'], " "))
        .unwrap_or_else(|| "a badge".to_string());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&issuer_pk),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(issuer_pk.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        AwardIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&issuer_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: issuer_pk.clone() }
                        span { class: "text-muted-foreground", "awarded you" }
                        span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-xs font-semibold",
                            "{badge_slug}"
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            div { class: "pl-11 mt-2",
                Link {
                    to: Route::BadgesHome {},
                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs font-medium bg-muted hover:bg-accent text-foreground transition",
                    AwardIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                    "View Badges"
                }
            }
        }
    }
}

#[component]
fn HighlightNotification(event: NostrEvent) -> Element {
    let author_pk = event.pubkey.to_hex();
    let meta = profiles::get_profile_tracked(&author_pk);
    let pk_for_queue = author_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));
    let display_name = display_name_for_tracked(&author_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
    let target_post = first_e_tag_validated(&event)
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    let comment_note = event
        .tags
        .iter()
        .find(|t| t.kind() == "comment")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let quote_text = event.content.trim();

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(author_pk.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        HighlighterIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: author_pk.clone() }
                        span { class: "text-muted-foreground", "highlighted your content" }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !quote_text.is_empty() {
                div { class: "pl-11 mt-2",
                    blockquote { class: "border-l-2 border-amber-500/70 bg-amber-500/[0.06] px-3 py-2 rounded-r-lg text-sm text-foreground/90 italic line-clamp-3",
                        "\"{quote_text}\""
                    }
                }
            }
            if let Some(note) = comment_note {
                div { class: "pl-11 mt-1.5 text-xs text-muted-foreground", "{note}" }
            }
            if let Some(post) = target_post {
                div { class: "pl-11",
                    NotificationTargetPreview { event: post }
                }
            }
        }
    }
}

#[component]
fn WikiMergeRequestNotification(event: NostrEvent) -> Element {
    let author_pk = event.pubkey.to_hex();
    let meta = profiles::get_profile_tracked(&author_pk);
    let pk_for_queue = author_pk.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));
    let display_name = display_name_for_tracked(&author_pk, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");
    let topic_slug = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let summary = event.content.trim();

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            alt: display_name.clone(),
                            author_pubkey: Some(author_pk.clone()),
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-sm flex-wrap min-w-0",
                        GitMergeIcon { class: "w-4 h-4 text-indigo-500 shrink-0".to_string() }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "font-semibold hover:underline truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: author_pk.clone() }
                        span { class: "text-muted-foreground", "proposed a wiki merge" }
                        if let Some(ref slug) = topic_slug {
                            Link {
                                to: Route::WikiSlug {
                                    slug: slug.clone(),
                                    prefer: None,
                                },
                                class: "inline-flex items-center px-2 py-0.5 rounded-md bg-indigo-500/12 text-indigo-600 dark:text-indigo-400 text-xs font-medium hover:underline",
                                "{slug}"
                            }
                        }
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums shrink-0 mt-1",
                    "{rel_time}"
                }
            }
            if !summary.is_empty() {
                div { class: "pl-11 mt-1.5 text-sm text-muted-foreground line-clamp-2",
                    "{summary}"
                }
            }
        }
    }
}

#[component]
fn QuoteNotification(
    event: NostrEvent,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let quoter_pubkey = event.pubkey.to_hex();
    let quoted_event_id = event.tags.iter().find_map(|tag| {
        if let Ok(nostr::nips::nip18::Nip18Tag::Quote { id, .. }) =
            nostr::nips::nip18::Nip18Tag::try_from(tag)
        {
            Some(id.to_hex())
        } else {
            None
        }
    });
    let validated_quoted_eid = quoted_event_id
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    let meta = profiles::get_profile_tracked(&quoter_pubkey);
    let pk_for_queue = quoter_pubkey.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    let quoted_post = validated_quoted_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    if let Some(ref post) = quoted_post
        && !my_pk.is_empty()
        && post.pubkey.to_hex() != my_pk
    {
        return rsx! {};
    }

    let display_name = display_name_for_tracked(&quoter_pubkey, meta.as_ref());
    let post_route = quoted_post.as_ref().map(route_for_event);
    let target_label = quoted_post
        .as_ref()
        .map(|p| format!("your {}", content_label_for_event(p).to_lowercase()))
        .unwrap_or_else(|| "your post".to_string());
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "px-4 py-3.5 hover:bg-accent/35 transition-colors",
            div { class: "flex items-center justify-between gap-2 mb-2 text-xs text-muted-foreground",
                div { class: "flex items-center gap-1.5 flex-wrap min-w-0",
                    QuoteIcon { class: "w-3.5 h-3.5 text-sky-500 shrink-0".to_string() }
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&quoter_pubkey),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        class: "font-semibold text-foreground hover:underline truncate",
                        "{display_name}"
                    }
                    WotAuthorCue { author_pubkey: quoter_pubkey.clone() }
                    span { "quoted" }
                    TargetInlineLink {
                        label: target_label,
                        route: post_route,
                        target_event_id: validated_quoted_eid.unwrap_or_default(),
                        is_calendar: false,
                    }
                }
                span { class: "text-[11px] tabular-nums shrink-0", "{rel_time}" }
            }
            NoteFollowReportBanner { event_id: event.id.to_hex() }
            NoteCard {
                event: event.clone(),
                collapsible: true,
                cached_muted_posts: cached_muted_posts.clone(),
                cached_blocked_users: cached_blocked_users.clone(),
                cached_muted_words: cached_muted_words.clone(),
            }
            if let Some(post) = quoted_post {
                NotificationTargetPreview { event: post }
            }
        }
    }
}
