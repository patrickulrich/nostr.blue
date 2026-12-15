use super::grouping::{
    ActorSummary, MultiSetKind, NotificationDisplayItem, NotificationMultiSet, ProfileZapGroup,
};
use super::NotificationType;
use crate::components::icons::LockIcon;
use crate::components::{
    ArticleCard, NoteCard, PhotoCard, PollCard, UserAvatar, VideoCard, VoiceMessageCard,
};
use crate::routes::Route;
use crate::services::payments::lnurl;
use crate::stores::{auth_store, notification_event_cache, profiles};
use crate::utils::nips::dip03;
use crate::utils::nips::nip57_verify::{self, ZapError, ZapExpectation};
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;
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
    crate::utils::format::truncate_pubkey(pubkey)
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
        21 | 22 => rsx! { VideoCard { event } },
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
        "bg-primary/5 border-l-2 border-l-primary"
    } else {
        ""
    };
    let inner = match item {
        NotificationDisplayItem::Single(notif) => render_notification(
            notif,
            cached_muted_posts,
            cached_blocked_users,
            cached_muted_words,
        ),
        NotificationDisplayItem::MultiSet(group) => rsx! {
            MultiSetCard {
                key: "{group.key}",
                group: group.clone(),
                cached_muted_posts,
                cached_blocked_users,
                cached_muted_words,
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
        div { class: "{unread_class}",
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
            rsx! {
                div {
                    key: "{event.id}",
                    class: "p-4 hover:bg-accent/50 transition",
                    div { class: "flex items-center gap-2 mb-2 text-sm text-muted-foreground",
                        span {
                            if matches!(notification, NotificationType::Mention(_)) {
                                "💬 mentioned you"
                            } else {
                                "↩️ replied to you"
                            }
                        }
                    }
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
        NotificationType::Reaction(event) => {
            rsx! {
                ReactionNotification {
                    key: "{event.id}",
                    event: event.clone(),
                    cached_muted_posts: cached_muted_posts.clone(),
                    cached_blocked_users: cached_blocked_users.clone(),
                    cached_muted_words: cached_muted_words.clone(),
                }
            }
        }
        NotificationType::Repost(event) => {
            rsx! {
                RepostNotification {
                    key: "{event.id}",
                    event: event.clone(),
                    cached_muted_posts: cached_muted_posts.clone(),
                    cached_blocked_users: cached_blocked_users.clone(),
                    cached_muted_words: cached_muted_words.clone(),
                }
            }
        }
        NotificationType::Quote(event) => {
            rsx! {
                QuoteNotification {
                    key: "{event.id}",
                    event: event.clone(),
                    cached_muted_posts: cached_muted_posts.clone(),
                    cached_blocked_users: cached_blocked_users.clone(),
                    cached_muted_words: cached_muted_words.clone(),
                }
            }
        }
        NotificationType::Zap(event) => {
            rsx! {
                ZapNotification {
                    key: "{event.id}",
                    event: event.clone(),
                    cached_muted_posts: cached_muted_posts.clone(),
                    cached_blocked_users: cached_blocked_users.clone(),
                    cached_muted_words: cached_muted_words.clone(),
                }
            }
        }
        NotificationType::AttestationRequest(event) => {
            rsx! {
                div {
                    key: "{event.id}",
                    class: "p-4 hover:bg-accent/50 transition",
                    div { class: "flex items-center gap-2 mb-2 text-sm text-muted-foreground",
                        span { "🛡 requested your attestation" }
                    }
                    crate::components::attestations::AttestationInlineCard {
                        event: event.clone(),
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
                class: "w-8 h-8 rounded-full bg-muted border-2 border-background flex items-center justify-center text-xs font-bold text-muted-foreground",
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
                    class: "w-8 h-8 rounded-full border-2 border-background".to_string(),
                    disc_class: "bg-accent text-foreground text-xs font-bold".to_string(),
                    alt: "Actor avatar".to_string(),
                    author_pubkey: Some(pk),
                }
            }
        }
    }
}

#[component]
fn MultiSetCard(
    group: NotificationMultiSet,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let mut expanded = use_signal(|| false);
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    // Queue any missing actor profiles once via the shared batching queue.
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

    // O(1) tracked lookup of the batch-prefetched target post.
    let target_post = notification_event_cache::get_cached_referenced_event_tracked(&group.target_event_id);
    if let Some(ref post) = target_post
        && !my_pk.is_empty() && post.pubkey.to_hex() != my_pk {
            return rsx! {};
        }

    let first_actor = group.actors.first();
    let second_actor = group.actors.get(1);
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

    let total_actors = group.actors.len();
    let actor_summary_text = match (total_actors, second_name) {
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
    };

    let (badge_icon, verb) = match group.kind {
        MultiSetKind::Reaction => (
            first_actor
                .and_then(|a| a.emoji.clone())
                .unwrap_or_else(|| "❤️".to_string()),
            "reacted to",
        ),
        MultiSetKind::Repost => ("🔁".to_string(), "reposted"),
        MultiSetKind::Zap => ("⚡".to_string(), "zapped"),
    };

    let post_route = target_post.as_ref().map(route_for_event);
    let visible_avatars = group.actors.iter().take(8).cloned().collect::<Vec<_>>();
    let overflow_count = total_actors.saturating_sub(8);

    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center justify-between gap-2 mb-2",
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "text-xl shrink-0", "{badge_icon}" }
                    div { class: "flex -space-x-2 overflow-hidden",
                        for (idx, actor) in visible_avatars.into_iter().enumerate() {
                            div { key: "av-{idx}-{actor.pubkey}",
                                ActorAvatarChip { actor }
                            }
                        }
                        if overflow_count > 0 {
                            div { class: "w-8 h-8 rounded-full bg-muted border-2 border-background flex items-center justify-center text-xs font-semibold text-muted-foreground",
                                "+{overflow_count}"
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "text-xs text-muted-foreground hover:text-foreground px-2 py-1 rounded hover:bg-accent transition shrink-0",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let cur = *expanded.peek();
                        expanded.set(!cur);
                    },
                    if *expanded.read() { "Hide" } else { "View all ({total_actors})" }
                }
            }
            div { class: "flex items-center gap-1.5 text-sm flex-wrap mb-2",
                span { class: "font-semibold", "{actor_summary_text}" }
                span { class: "text-muted-foreground", "{verb}" }
                if let Some(route) = post_route {
                    Link {
                        to: route,
                        class: "text-muted-foreground hover:underline",
                        "your post"
                    }
                } else {
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::note_route_id(
                                &group.target_event_id,
                                None,
                            ),
                        },
                        class: "text-muted-foreground hover:underline",
                        "your post"
                    }
                }
                if group.kind == MultiSetKind::Zap && group.total_zap_sats > 0 {
                    span { class: "text-yellow-600 dark:text-yellow-400 font-bold",
                        "· {group.total_zap_sats} sats"
                    }
                }
            }
            if *expanded.read() {
                div { class: "mb-2 flex flex-wrap gap-2 rounded-lg bg-muted/40 p-2",
                    for (idx, actor) in group.actors.iter().enumerate() {
                        {
                            let pk = actor.pubkey.clone();
                            let meta = if pk.is_empty() {
                                None
                            } else {
                                profiles::get_profile_tracked(&pk)
                            };
                            let name = display_name_for_tracked(&pk, meta.as_ref());
                            let detail = match group.kind {
                                MultiSetKind::Reaction => actor.emoji.clone().unwrap_or_default(),
                                MultiSetKind::Zap => actor
                                    .zap_sats
                                    .map(|s| format!("⚡ {s}"))
                                    .unwrap_or_default(),
                                MultiSetKind::Repost => String::new(),
                            };
                            rsx! {
                                div {
                                    key: "exp-{idx}-{pk}",
                                    class: "inline-flex items-center gap-1.5 rounded-full bg-background border border-border px-2.5 py-1 text-xs",
                                    if pk.is_empty() {
                                        span { "{name}" }
                                    } else {
                                        Link {
                                            to: Route::AddressViewer {
                                                address: crate::utils::nips::nip19_urls::profile_route_id(&pk),
                                            },
                                            onclick: move |e: MouseEvent| e.stop_propagation(),
                                            class: "font-medium hover:underline",
                                            "{name}"
                                        }
                                    }
                                    if !detail.is_empty() {
                                        span { class: "text-muted-foreground", "{detail}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(post) = target_post {
                div { class: "mt-2",
                    EventCard {
                        event: post,
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            }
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

    let first_actor = group.actors.first();
    let second_actor = group.actors.get(1);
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
    let total_actors = group.actors.len();
    let summary = match (total_actors, second_name) {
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
    };
    let visible_avatars = group.actors.iter().take(8).cloned().collect::<Vec<_>>();
    let overflow_count = total_actors.saturating_sub(8);

    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center justify-between gap-2 mb-2",
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "text-yellow-500 text-2xl shrink-0", "⚡" }
                    div { class: "flex -space-x-2 overflow-hidden",
                        for (idx, actor) in visible_avatars.into_iter().enumerate() {
                            div { key: "pz-av-{idx}-{actor.pubkey}",
                                ActorAvatarChip { actor }
                            }
                        }
                        if overflow_count > 0 {
                            div { class: "w-8 h-8 rounded-full bg-muted border-2 border-background flex items-center justify-center text-xs font-semibold text-muted-foreground",
                                "+{overflow_count}"
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "text-xs text-muted-foreground hover:text-foreground px-2 py-1 rounded hover:bg-accent transition shrink-0",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let cur = *expanded.peek();
                        expanded.set(!cur);
                    },
                    if *expanded.read() { "Hide" } else { "View all ({total_actors})" }
                }
            }
            div { class: "flex items-center gap-1.5 text-sm flex-wrap",
                span { class: "font-semibold", "{summary}" }
                span { class: "text-muted-foreground", "zapped your profile" }
                if group.total_zap_sats > 0 {
                    span { class: "text-yellow-600 dark:text-yellow-400 font-bold",
                        "· {group.total_zap_sats} sats"
                    }
                }
            }
            if *expanded.read() {
                div { class: "mt-2 flex flex-wrap gap-2 rounded-lg bg-muted/40 p-2",
                    for (idx, actor) in group.actors.iter().enumerate() {
                        {
                            let pk = actor.pubkey.clone();
                            let meta = if pk.is_empty() {
                                None
                            } else {
                                profiles::get_profile_tracked(&pk)
                            };
                            let name = display_name_for_tracked(&pk, meta.as_ref());
                            let sats_label = actor
                                .zap_sats
                                .map(|s| format!("⚡ {s}"))
                                .unwrap_or_default();
                            rsx! {
                                div {
                                    key: "pz-exp-{idx}-{pk}",
                                    class: "inline-flex items-center gap-1.5 rounded-full bg-background border border-border px-2.5 py-1 text-xs",
                                    if pk.is_empty() {
                                        span { "{name}" }
                                    } else {
                                        Link {
                                            to: Route::AddressViewer {
                                                address: crate::utils::nips::nip19_urls::profile_route_id(&pk),
                                            },
                                            onclick: move |e: MouseEvent| e.stop_propagation(),
                                            class: "font-medium hover:underline",
                                            "{name}"
                                        }
                                    }
                                    if !sats_label.is_empty() {
                                        span { class: "text-yellow-600 dark:text-yellow-400 font-semibold", "{sats_label}" }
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

#[component]
fn ReactionNotification(
    event: NostrEvent,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let reactor_pubkey = event.pubkey.to_hex();
    let custom_emoji_url = if event.content.starts_with(':') && event.content.ends_with(':') {
        let shortcode = event.content.trim_matches(':');
        event.tags.iter().find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|k| k == "emoji").unwrap_or(false)
                && slice.get(1).map(|s| s == shortcode).unwrap_or(false)
            {
                slice.get(2).cloned()
            } else {
                None
            }
        })
    } else {
        None
    };
    let reaction_emoji = if event.content.is_empty() || event.content == "+" {
        "❤️".to_string()
    } else if event.content == "-" {
        "👎".to_string()
    } else {
        event.content.clone()
    };
    let reacted_event_id = event
        .tags
        .iter()
        .find(|tag| {
            tag.single_letter_tag()
                == nostr::filter::SingleLetterTag::from_char('e').ok()
        })
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());
    let validated_reacted_eid = reacted_event_id
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    // O(1) tracked profile lookup + batched prefetch queue (zero per-card REQ!).
    let meta = profiles::get_profile_tracked(&reactor_pubkey);
    let pk_for_queue = reactor_pubkey.clone();
    use_effect(use_reactive!(|pk_for_queue| {
        if profiles::get_profile(&pk_for_queue).is_none() {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    // O(1) tracked target post lookup populated by batch prefetch_notification_posts.
    let reacted_post = validated_reacted_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    if let Some(ref post) = reacted_post
        && !my_pk.is_empty() && post.pubkey.to_hex() != my_pk {
            return rsx! {};
        }

    let display_name = display_name_for_tracked(&reactor_pubkey, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let post_route = reacted_post.as_ref().map(route_for_event);

    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&reactor_pubkey),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    UserAvatar {
                        picture: avatar_picture,
                        name: display_name.clone(),
                        class: "w-10 h-10 rounded-full shrink-0".to_string(),
                        alt: display_name.clone(),
                        author_pubkey: Some(reactor_pubkey.clone()),
                    }
                }
                div { class: "flex items-center gap-2 text-sm flex-wrap",
                    if let Some(emoji_url) = custom_emoji_url {
                        img {
                            src: "{emoji_url}",
                            alt: "{reaction_emoji}",
                            class: "w-6 h-6 inline-block",
                        }
                    } else {
                        span { class: "text-2xl", "{reaction_emoji}" }
                    }
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&reactor_pubkey),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        class: "font-semibold hover:underline",
                        "{display_name}"
                    }
                    span { class: "text-muted-foreground", "reacted to" }
                    if let Some(route) = post_route {
                        Link {
                            to: route,
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else if let Some(ref eid) = validated_reacted_eid {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::note_route_id(eid, None),
                            },
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else {
                        span { class: "text-muted-foreground", "your post" }
                    }
                }
            }
            if let Some(post) = reacted_post {
                div { class: "ml-13 mt-2",
                    EventCard {
                        event: post,
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            }
        }
    }
}

#[component]
fn RepostNotification(
    event: NostrEvent,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let reposter_pubkey = event.pubkey.to_hex();
    let reposted_event_id = event
        .tags
        .iter()
        .find(|tag| {
            tag.single_letter_tag()
                == nostr::filter::SingleLetterTag::from_char('e').ok()
        })
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());
    let validated_reposted_eid = reposted_event_id
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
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
        && !my_pk.is_empty() && post.pubkey.to_hex() != my_pk {
            return rsx! {};
        }

    let display_name = display_name_for_tracked(&reposter_pubkey, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let post_route = reposted_post.as_ref().map(route_for_event);

    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    UserAvatar {
                        picture: avatar_picture,
                        name: display_name.clone(),
                        class: "w-10 h-10 rounded-full shrink-0".to_string(),
                        alt: display_name.clone(),
                        author_pubkey: Some(reposter_pubkey.clone()),
                    }
                }
                div { class: "flex items-center gap-2 text-sm flex-wrap",
                    span { class: "text-green-500 text-2xl", "🔁" }
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        class: "font-semibold hover:underline",
                        "{display_name}"
                    }
                    span { class: "text-muted-foreground", "reposted" }
                    if let Some(route) = post_route {
                        Link {
                            to: route,
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else if let Some(ref eid) = validated_reposted_eid {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::note_route_id(eid, None),
                            },
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else {
                        span { class: "text-muted-foreground", "your post" }
                    }
                }
            }
            if let Some(post) = reposted_post {
                div { class: "ml-13 mt-2",
                    EventCard {
                        event: post,
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            }
        }
    }
}

#[component]
fn ZapNotification(
    event: NostrEvent,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let _lnurl_keys = lnurl::LNURL_PUBKEY_VERSION();
    let my_pubkey = auth_store::get_pubkey()
        .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok());
    let expected = ZapExpectation {
        target_pubkey: my_pubkey.as_ref(),
        ..Default::default()
    };
    let verification = nip57_verify::verify_zap_receipt(&event, &expected);
    if let Err(ZapError::UnboundSigner) = &verification
        && let Some(recipient) = nip57_verify::zap_receipt_recipient(&event) {
            lnurl::request_lnurl_pubkey_resolution(&recipient);
        }
    let forged = matches!(&verification, Err(e) if *e != ZapError::UnboundSigner);
    if forged {
        return rsx! {};
    }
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
    let zapped_event_id = event
        .tags
        .iter()
        .find(|tag| {
            tag.single_letter_tag()
                == nostr::filter::SingleLetterTag::from_char('e').ok()
        })
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());
    let is_profile_zap = zapped_event_id.is_none();
    let validated_zapped_eid = zapped_event_id
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    // DIP-03 private zap decryption (runs once per private zap card).
    {
        let zap_request_for_decrypt = zap_request_event.clone();
        let mut resolved_sig = private_zap_resolved;
        let mut failed_sig = private_zap_failed;
        use_effect(move || {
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
        });
    }

    let private_resolved = private_zap_resolved.read().is_some();
    let zapper_link_pubkey = private_zap_resolved
        .read()
        .as_ref()
        .map(|dec| dec.sender_pubkey.to_hex())
        .unwrap_or_else(|| zapper_pubkey.clone());

    let pk_for_queue = zapper_link_pubkey.clone();
    let fetch_zapper_profile = (!is_private_zap || private_resolved) && !is_anonymous_zap;
    use_effect(use_reactive!(|pk_for_queue, fetch_zapper_profile| {
        if fetch_zapper_profile
            && !pk_for_queue.is_empty()
            && profiles::get_profile(&pk_for_queue).is_none()
        {
            profiles::queue_profile_request(pk_for_queue.clone());
        }
    }));

    let zapped_post = validated_zapped_eid
        .as_deref()
        .and_then(notification_event_cache::get_cached_referenced_event_tracked);
    if let Some(ref post) = zapped_post
        && !my_pk.is_empty() && post.pubkey.to_hex() != my_pk {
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

    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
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
                                    class: "w-10 h-10 rounded-full shrink-0".to_string(),
                                    alt: display_name.clone(),
                                    author_pubkey: Some(zapper_link_pubkey.clone()),
                                }
                            }
                        },
                        ZapperDisplay::PendingPrivate => rsx! {
                            div {
                                class: "w-10 h-10 rounded-full bg-muted flex items-center justify-center shrink-0 text-muted-foreground",
                                LockIcon { class: "w-5 h-5".to_string() }
                            }
                        },
                        ZapperDisplay::Anonymous => rsx! {
                            div {
                                class: "w-10 h-10 rounded-full bg-muted flex items-center justify-center shrink-0 text-sm font-bold text-muted-foreground",
                                "?"
                            }
                        },
                    }
                }
                div { class: "flex items-center gap-2 text-sm flex-wrap",
                    span { class: "text-yellow-500 text-2xl", "⚡" }
                    {
                        match display_mode {
                            ZapperDisplay::Named => rsx! {
                                Link {
                                    to: Route::AddressViewer {
                                        address: crate::utils::nips::nip19_urls::profile_route_id(&zapper_link_pubkey),
                                    },
                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                    class: "font-semibold hover:underline",
                                    "{display_name}"
                                }
                            },
                            ZapperDisplay::PendingPrivate => rsx! {
                                span { class: "font-semibold", "Private zap" }
                                span {
                                    class: "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded bg-accent text-muted-foreground",
                                    LockIcon { class: "w-3 h-3".to_string() }
                                    "Decrypting..."
                                }
                            },
                            ZapperDisplay::Anonymous => rsx! {
                                span { class: "font-semibold", "Anonymous" }
                                if is_private_zap {
                                    span {
                                        class: "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded bg-accent text-muted-foreground",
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
                    } else if let Some(route) = post_route {
                        Link {
                            to: route,
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else if let Some(ref eid) = validated_zapped_eid {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::note_route_id(eid, None),
                            },
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else {
                        span { class: "text-muted-foreground", "your post" }
                    }
                    if let Some(amount) = zap_amount_sats {
                        span { class: "text-yellow-600 dark:text-yellow-400 font-bold",
                            "{amount} sats"
                        }
                    }
                }
            }
            if let Some(decrypted) = private_zap_resolved.read().as_ref() {
                if let Some(message) = &decrypted.message {
                    div {
                        class: "ml-13 mt-1 text-sm text-muted-foreground border-l-2 border-border pl-2",
                        "{message}"
                    }
                }
            }
            if !is_profile_zap {
                if let Some(post) = zapped_post {
                    div { class: "ml-13 mt-2",
                        EventCard {
                            event: post,
                            collapsible: true,
                            cached_muted_posts: cached_muted_posts.clone(),
                            cached_blocked_users: cached_blocked_users.clone(),
                            cached_muted_words: cached_muted_words.clone(),
                        }
                    }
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
        && !my_pk.is_empty() && post.pubkey.to_hex() != my_pk {
            return rsx! {};
        }

    let display_name = display_name_for_tracked(&quoter_pubkey, meta.as_ref());
    let avatar_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let post_route = quoted_post.as_ref().map(route_for_event);

    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&quoter_pubkey),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    UserAvatar {
                        picture: avatar_picture,
                        name: display_name.clone(),
                        class: "w-10 h-10 rounded-full shrink-0".to_string(),
                        alt: display_name.clone(),
                        author_pubkey: Some(quoter_pubkey.clone()),
                    }
                }
                div { class: "flex items-center gap-2 text-sm flex-wrap",
                    span { class: "text-blue-500 text-2xl", "📝" }
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&quoter_pubkey),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        class: "font-semibold hover:underline",
                        "{display_name}"
                    }
                    span { class: "text-muted-foreground", "quoted" }
                    if let Some(route) = post_route {
                        Link {
                            to: route,
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else if let Some(ref eid) = validated_quoted_eid {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::note_route_id(eid, None),
                            },
                            class: "text-muted-foreground hover:underline",
                            "your post"
                        }
                    } else {
                        span { class: "text-muted-foreground", "your post" }
                    }
                }
            }
            div { class: "ml-13 mt-2",
                NoteCard {
                    event: event.clone(),
                    collapsible: true,
                    cached_muted_posts: cached_muted_posts.clone(),
                    cached_blocked_users: cached_blocked_users.clone(),
                    cached_muted_words: cached_muted_words.clone(),
                }
            }
            if let Some(post) = quoted_post {
                div { class: "ml-13 mt-2",
                    EventCard {
                        event: post,
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            }
        }
    }
}
