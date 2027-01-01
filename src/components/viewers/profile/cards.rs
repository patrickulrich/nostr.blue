use crate::components::icons::{
    CheckIcon, CopyIcon, ExternalLinkIcon, LayersIcon, ListIcon, LockIcon, PlusIcon, RadioIcon,
    ShieldIcon, StarFilledIcon, UsersIcon, VideoIcon, ZapIcon,
};
use crate::components::rich_content::mentions::{MentionRenderer, TextLinkMention};
use crate::components::viewers::profile::types::{
    get_display_name, ProfilePacksData, ProfileRelaysData,
};
use crate::components::{EncryptedMediaImage, PackCard, PackCardSkeleton};
use crate::hooks::use_author_metadata;
use crate::platform::timestamp::now_secs;
use crate::routes::home::types::{FeedType, ACTIVE_HOME_FEED};
use crate::routes::Route;
use crate::stores::stories_store::{seen, StoryGroup};
use crate::stores::{nostr_client, profiles};
use crate::utils::content_parser::{parse_content, ContentToken};
use crate::utils::custom_emoji::render_custom_emoji_text;
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nips::dip03;
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::stories as story_wire;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

pub(crate) fn render_bio_content(about: &str, emoji_map: &HashMap<String, String>) -> Element {
    let tokens = parse_content(about, &[]);
    let mut elements: Vec<Element> = Vec::new();
    for (idx, token) in tokens.into_iter().enumerate() {
        let el = match token {
            ContentToken::Text(text) => {
                if emoji_map.is_empty() {
                    rsx! { span { key: "{idx}", "{text}" } }
                } else {
                    rsx! {
                        span { key: "{idx}",
                            {render_custom_emoji_text(
                                &text,
                                emoji_map,
                                "inline-block h-5 w-5 align-text-bottom mx-0.5 object-contain",
                            )}
                        }
                    }
                }
            }
            ContentToken::Link(url) => {
                let is_safe = url.starts_with("http://")
                    || url.starts_with("https://")
                    || url.starts_with("nostr:");
                if is_safe {
                    rsx! {
                        a {
                            key: "{idx}",
                            href: "{url}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "text-primary hover:underline break-all",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            "{url}"
                        }
                    }
                } else {
                    rsx! { span { key: "{idx}", "{url}" } }
                }
            }
            ContentToken::Mention(mention) => {
                rsx! {
                    span { key: "{idx}",
                        MentionRenderer { mention: mention.clone() }
                    }
                }
            }
            ContentToken::EventMention(mention) => {
                rsx! {
                    span { key: "{idx}",
                        TextLinkMention { mention: mention.clone() }
                    }
                }
            }
            ContentToken::Hashtag(tag) => {
                rsx! {
                    Link {
                        key: "{idx}",
                        to: Route::Hashtag { tag: tag.clone() },
                        class: "text-primary font-medium hover:underline",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        "#{tag}"
                    }
                }
            }
            _ => {
                rsx! { span { key: "{idx}" } }
            }
        };
        elements.push(el);
    }
    rsx! { {elements.into_iter()} }
}

#[component]
pub(crate) fn ProfileTabButton(
    label: &'static str,
    active: bool,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "shrink-0 px-3.5 py-3 text-sm font-semibold hover:bg-accent/60 transition relative cursor-pointer",
            onclick: move |e| onclick.call(e),
            span {
                class: if active { "text-foreground" } else { "text-muted-foreground" },
                "{label}"
            }
            if active {
                div { class: "absolute bottom-0 left-2 right-2 h-0.5 bg-primary rounded-full" }
            }
        }
    }
}

/// Compact 24h Story Frames strip rendered at the top of **Media → Photos**.
/// Shares the single author-stories fetch with the Living Hero Avatar ring.
/// Collapses to zero height when empty on other people's profiles.
#[component]
pub(crate) fn ProfileStoryFramesStrip(
    story_group: Option<StoryGroup>,
    is_own_profile: bool,
    on_open_story: EventHandler<usize>,
) -> Element {
    let stories = story_group
        .as_ref()
        .map(|g| g.stories.clone())
        .unwrap_or_default();
    if stories.is_empty() && !is_own_profile {
        return rsx! {};
    }
    let now = now_secs();
    let seen_set = seen::seen_set_tracked();

    rsx! {
        div { class: "border-b border-border/70 px-4 py-3 bg-muted/15",
            div { class: "flex items-center justify-between gap-2 mb-2.5",
                div { class: "flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    span { class: "w-2 h-2 rounded-full bg-gradient-to-tr from-amber-400 via-rose-500 to-violet-500" }
                    span {
                        if stories.is_empty() {
                            "Active Stories (24h)"
                        } else {
                            "Active Stories · {stories.len()}"
                        }
                    }
                }
                if is_own_profile {
                    Link {
                        to: Route::StoryNew {},
                        class: "inline-flex items-center gap-1 text-xs font-semibold text-primary hover:underline",
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "New story" }
                    }
                }
            }
            div { class: "flex gap-2.5 overflow-x-auto scrollbar-hide pb-0.5",
                if is_own_profile && stories.is_empty() {
                    Link {
                        to: Route::StoryNew {},
                        class: "w-24 aspect-[9/16] rounded-xl border border-dashed border-border hover:border-primary/60 bg-card/70 hover:bg-accent/50 transition flex flex-col items-center justify-center gap-1.5 text-center px-2 shrink-0",
                        div { class: "w-8 h-8 rounded-full nb-orb-surface flex items-center justify-center",
                            PlusIcon { class: "w-4 h-4 text-blue-500".to_string() }
                        }
                        span { class: "text-[11px] font-medium text-muted-foreground leading-tight",
                            "Add 24h story"
                        }
                    }
                }
                for (idx, story) in stories.iter().enumerate() {
                    {
                        let is_seen = seen_set.contains(&story.id);
                        let expires_at = story
                            .expires_at
                            .unwrap_or_else(|| story.created_at.saturating_add(story_wire::STORY_WINDOW_SECS));
                        let rem_secs = expires_at.saturating_sub(now);
                        let rem_label = if rem_secs >= 3600 {
                            format!("{}h left", (rem_secs / 3600).max(1))
                        } else {
                            format!("{}m left", (rem_secs / 60).max(1))
                        };
                        let thumb_url = if story.media.is_video {
                            story.media.preview.clone()
                        } else {
                            Some(story.media.url.clone())
                        };
                        let enc_for_thumb = if story.media.is_video {
                            story.media.preview_encryption.clone()
                        } else {
                            story.media.encryption.clone()
                        };
                        let ring_class = if story.is_private && !is_seen {
                            "ring-2 ring-emerald-500"
                        } else if !is_seen {
                            "ring-2 ring-rose-500/80"
                        } else {
                            "ring-1 ring-border"
                        };
                        rsx! {
                            button {
                                key: "story-frame-{story.id}",
                                r#type: "button",
                                class: "relative w-24 aspect-[9/16] rounded-xl overflow-hidden bg-muted shrink-0 group cursor-pointer text-left {ring_class}",
                                onclick: move |_| on_open_story.call(idx),
                                if let (Some(url), Some(enc)) = (thumb_url.clone(), enc_for_thumb) {
                                    EncryptedMediaImage {
                                        url,
                                        encryption: enc,
                                        alt: "Story frame".to_string(),
                                        container_class: "w-full h-full".to_string(),
                                        class: "w-full h-full object-cover group-hover:scale-105 transition duration-200".to_string(),
                                        reserve_aspect: false,
                                    }
                                } else if let Some(url) = thumb_url {
                                    img {
                                        src: "{url}",
                                        alt: "Story frame",
                                        loading: "lazy",
                                        class: "w-full h-full object-cover group-hover:scale-105 transition duration-200",
                                    }
                                } else {
                                    div { class: "w-full h-full flex items-center justify-center bg-muted",
                                        VideoIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                                    }
                                }
                                div { class: "absolute inset-0 bg-gradient-to-t from-black/75 via-transparent to-black/25 pointer-events-none" }
                                if story.is_private {
                                    span {
                                        class: "absolute top-1.5 right-1.5 w-5 h-5 rounded-full bg-emerald-500 text-white flex items-center justify-center shadow",
                                        title: "Close Friends story",
                                        StarFilledIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                                div { class: "absolute bottom-1.5 left-1.5 right-1.5 flex items-center justify-between gap-1",
                                    span { class: "px-1.5 py-0.5 rounded-full bg-black/65 text-white text-[10px] font-medium backdrop-blur-xs",
                                        "{rem_label}"
                                    }
                                    if story.media.is_video {
                                        VideoIcon { class: "w-3 h-3 text-white/90 shrink-0".to_string() }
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

/// Profile Relays & Blossom servers tab (`10002`, `10050`, `10063`).
#[component]
pub(crate) fn ProfileRelaysTab(data: ProfileRelaysData) -> Element {
    let toast = consume_toast();
    let nav = navigator();

    if !data.loaded {
        return rsx! {
            div { class: "p-4 space-y-3",
                for _ in 0..4 {
                    div { class: "h-14 rounded-xl bg-muted animate-pulse" }
                }
            }
        };
    }

    // Merge read & write relays into unified NIP-65 rows with Read / Write pills.
    let mut nip65_urls: Vec<String> = Vec::new();
    for u in data.read.iter().chain(data.write.iter()) {
        if !nip65_urls.contains(u) {
            nip65_urls.push(u.clone());
        }
    }
    let has_any = !nip65_urls.is_empty() || !data.dm.is_empty() || !data.blossom.is_empty();
    if !has_any {
        return rsx! {
            div { class: "py-14 px-4 flex flex-col items-center text-center gap-3",
                div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                    RadioIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                }
                p { class: "text-sm text-muted-foreground",
                    "No published relays or Blossom servers found"
                }
            }
        };
    }

    rsx! {
        div { class: "p-4 space-y-5",
            if !nip65_urls.is_empty() {
                div { class: "space-y-2",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground px-1",
                        "Outbox & Inbox Relays (NIP-65)"
                    }
                    div { class: "space-y-2",
                        for url in nip65_urls {
                            {
                                let is_read = data.read.contains(&url);
                                let is_write = data.write.contains(&url);
                                let domain = url
                                    .trim_start_matches("wss://")
                                    .trim_start_matches("ws://")
                                    .trim_end_matches('/')
                                    .to_string();
                                let url_copy = url.clone();
                                let url_feed = url.clone();
                                let domain_feed = domain.clone();
                                rsx! {
                                    div {
                                        key: "nip65-{url}",
                                        class: "flex items-center justify-between gap-2 p-3 rounded-xl border border-border bg-card",
                                        div { class: "min-w-0 flex-1",
                                            div { class: "flex items-center gap-2 min-w-0",
                                                RadioIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                                span { class: "text-sm font-medium truncate", "{domain}" }
                                            }
                                            div { class: "flex items-center gap-1.5 mt-1",
                                                if is_read {
                                                    span { class: "px-1.5 py-0.5 rounded text-[10px] font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400",
                                                        "Read"
                                                    }
                                                }
                                                if is_write {
                                                    span { class: "px-1.5 py-0.5 rounded text-[10px] font-semibold bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
                                                        "Write"
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent text-foreground transition cursor-pointer",
                                                title: "Browse this relay on Home",
                                                onclick: move |_| {
                                                    *ACTIVE_HOME_FEED.write() = FeedType::RelayFeed {
                                                        url: url_feed.clone(),
                                                        name: domain_feed.clone(),
                                                    };
                                                    nav.push(Route::Home {
                                                        list: String::new(),
                                                    });
                                                },
                                                "Open Feed"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "p-2 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                title: "Copy relay URL",
                                                aria_label: "Copy relay URL",
                                                onclick: move |_| {
                                                    let u = url_copy.clone();
                                                    spawn(async move {
                                                        if crate::platform::clipboard::copy_to_clipboard(&u).await.is_ok() {
                                                            toast.success(
                                                                "Copied relay URL".to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                            );
                                                        }
                                                    });
                                                },
                                                CopyIcon { class: "w-4 h-4".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !data.dm.is_empty() {
                div { class: "space-y-2",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground px-1",
                        "Private Message Relays (NIP-17)"
                    }
                    div { class: "space-y-2",
                        for url in data.dm.iter() {
                            {
                                let domain = url
                                    .trim_start_matches("wss://")
                                    .trim_start_matches("ws://")
                                    .trim_end_matches('/')
                                    .to_string();
                                let url_copy = url.clone();
                                rsx! {
                                    div {
                                        key: "dm-{url}",
                                        class: "flex items-center justify-between gap-2 p-3 rounded-xl border border-border bg-card",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            LockIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                            span { class: "text-sm font-medium truncate", "{domain}" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "p-2 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                                            title: "Copy DM relay URL",
                                            onclick: move |_| {
                                                let u = url_copy.clone();
                                                spawn(async move {
                                                    if crate::platform::clipboard::copy_to_clipboard(&u).await.is_ok() {
                                                        toast.success(
                                                            "Copied DM relay URL".to_string(),
                                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                                        );
                                                    }
                                                });
                                            },
                                            CopyIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !data.blossom.is_empty() {
                div { class: "space-y-2",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground px-1",
                        "Blossom Media Servers (BUD-03)"
                    }
                    div { class: "space-y-2",
                        for url in data.blossom.iter() {
                            {
                                let url_copy = url.clone();
                                rsx! {
                                    div {
                                        key: "blossom-{url}",
                                        class: "flex items-center justify-between gap-2 p-3 rounded-xl border border-border bg-card",
                                        div { class: "min-w-0 flex-1",
                                            span { class: "text-sm font-mono truncate block", "{url}" }
                                        }
                                        div { class: "flex items-center gap-1 shrink-0",
                                            if let Some(href) = crate::utils::validation::safe_external_href(url) {
                                                a {
                                                    href: "{href}",
                                                    target: "_blank",
                                                    rel: "noopener noreferrer",
                                                    class: "p-2 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition",
                                                    title: "Open server",
                                                    ExternalLinkIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "p-2 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                title: "Copy Blossom server URL",
                                                onclick: move |_| {
                                                    let u = url_copy.clone();
                                                    spawn(async move {
                                                        if crate::platform::clipboard::copy_to_clipboard(&u).await.is_ok() {
                                                            toast.success(
                                                                "Copied server URL".to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                            );
                                                        }
                                                    });
                                                },
                                                CopyIcon { class: "w-4 h-4".to_string() }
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
    }
}

/// Profile Packs & Lists tab (Kind `39089` Follow Packs + public Kind `30000` People Lists).
#[component]
pub(crate) fn ProfilePacksTab(data: ProfilePacksData) -> Element {
    if !data.loaded {
        return rsx! {
            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4 p-4",
                for _ in 0..4 {
                    PackCardSkeleton {}
                }
            }
        };
    }
    if data.packs.is_empty() && data.lists.is_empty() {
        return rsx! {
            div { class: "py-14 px-4 flex flex-col items-center text-center gap-3",
                div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                    LayersIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                }
                p { class: "text-sm text-muted-foreground",
                    "No follow packs or public lists yet"
                }
            }
        };
    }

    rsx! {
        div { class: "p-4 space-y-6",
            if !data.packs.is_empty() {
                div { class: "space-y-3",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground px-1",
                        "Follow Packs ({data.packs.len()})"
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        for pack in data.packs.iter() {
                            PackCard { key: "{pack.naddr}", pack: pack.clone() }
                        }
                    }
                }
            }
            if !data.lists.is_empty() {
                div { class: "space-y-3",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground px-1",
                        "Public People Lists ({data.lists.len()})"
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                        for list in data.lists.iter() {
                            PublicPeopleListCard {
                                key: "{list.id}",
                                event: list.clone(),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn PublicPeopleListCard(event: NostrEvent) -> Element {
    let title = event
        .tags
        .iter()
        .find(|t| {
            matches!(
                t.as_slice().first().map(|s| s.as_str()),
                Some("title") | Some("name")
            )
        })
        .and_then(|t| t.as_slice().get(1).cloned())
        .or_else(|| event.tags.identifier())
        .unwrap_or_else(|| "Untitled List".to_string());
    let description = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("description"))
        .and_then(|t| t.as_slice().get(1).cloned())
        .filter(|s| !s.is_empty());
    let member_pks: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
        .filter_map(|t| {
            t.as_slice()
                .get(1)
                .filter(|pk| PublicKey::from_hex(pk).is_ok())
                .cloned()
        })
        .collect();
    let member_count = member_pks.len();
    let list_naddr = event.tags.identifier().and_then(|d| {
        Coordinate::new(Kind::FollowSet, event.pubkey)
            .identifier(d)
            .to_bech32()
            .ok()
    });
    let card_body = rsx! {
        div { class: "flex items-start justify-between gap-2",
            div { class: "flex items-center gap-2 min-w-0",
                div { class: "w-8 h-8 rounded-lg bg-primary/10 text-primary flex items-center justify-center shrink-0",
                    ListIcon { class: "w-4 h-4".to_string() }
                }
                div { class: "min-w-0",
                    h4 { class: "font-semibold text-sm truncate text-foreground", "{title}" }
                    div { class: "flex items-center gap-1 text-xs text-muted-foreground",
                        UsersIcon { class: "w-3 h-3".to_string() }
                        span { "{member_count} members" }
                    }
                }
            }
        }
        if let Some(ref desc) = description {
            p { class: "text-xs text-muted-foreground line-clamp-2 mt-2", "{desc}" }
        }
        if !member_pks.is_empty() {
            div { class: "flex items-center mt-2.5",
                div { class: "flex -space-x-2",
                    for pk in member_pks.iter().take(5) {
                        {
                            let profile = profiles::get_profile_tracked(pk);
                            let pic = profile
                                .as_ref()
                                .and_then(|p| p.picture.clone())
                                .filter(|u| is_valid_http_url(u));
                            let initial = profile
                                .as_ref()
                                .and_then(profiles::display_name_or_name)
                                .and_then(|n| n.chars().next())
                                .unwrap_or('?')
                                .to_uppercase()
                                .to_string();
                            rsx! {
                                if let Some(url) = pic {
                                    img {
                                        key: "{pk}",
                                        src: "{url}",
                                        alt: "Member",
                                        class: "w-6 h-6 rounded-full object-cover border-2 border-card",
                                    }
                                } else {
                                    div {
                                        key: "{pk}",
                                        class: "w-6 h-6 rounded-full border-2 border-card bg-muted flex items-center justify-center text-[10px] font-medium text-muted-foreground",
                                        "{initial}"
                                    }
                                }
                            }
                        }
                    }
                }
                if member_count > 5 {
                    span { class: "ml-2 text-xs text-muted-foreground", "+{member_count - 5}" }
                }
            }
        }
    };

    if let Some(addr) = list_naddr {
        rsx! {
            Link {
                to: Route::AddressViewer { address: addr },
                class: "block p-3.5 rounded-xl border border-border bg-card hover:border-primary/50 transition",
                {card_body}
            }
        }
    } else {
        rsx! {
            div { class: "p-3.5 rounded-xl border border-border bg-card",
                {card_body}
            }
        }
    }
}

/// Guard shown in Posts & Replies when viewing a blocked user's profile.
#[component]
pub(crate) fn UserBlockedProfileGuard(
    pubkey_hex: String,
    display_name: String,
    on_reveal: EventHandler<()>,
) -> Element {
    let mut unblocking = use_signal(|| false);
    let pk_unblock = pubkey_hex.clone();

    rsx! {
        div { class: "py-14 px-6 flex flex-col items-center text-center gap-3",
            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center",
                ShieldIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
            }
            h3 { class: "text-base font-bold", "You blocked {display_name}" }
            p { class: "text-sm text-muted-foreground max-w-sm",
                "Posts and replies from this account are hidden while they are on your block list."
            }
            div { class: "flex flex-wrap items-center justify-center gap-2 mt-2",
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-full text-sm font-semibold border border-border hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_reveal.call(()),
                    "Show posts anyway"
                }
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-full text-sm font-semibold bg-foreground text-background hover:opacity-90 transition disabled:opacity-50 cursor-pointer",
                    disabled: *unblocking.read(),
                    onclick: move |_| {
                        let pk = pk_unblock.clone();
                        unblocking.set(true);
                        spawn(async move {
                            let _ = nostr_client::unblock_user(pk).await;
                            unblocking.set(false);
                        });
                    },
                    if *unblocking.read() { "Unblocking…" } else { "Unblock" }
                }
            }
        }
    }
}

/// Compact square tile for the 3-column Profile Media → Photos contact sheet.
#[component]
pub(crate) fn ProfilePhotoGridTile(event: NostrEvent) -> Element {
    let Some(post) = nostrblue_protocol::nip68::PhotoPost::parse_public(&event) else {
        return rsx! {};
    };
    let Some(first) = post.images.first() else {
        return rsx! {};
    };
    let has_cw = post.content_warning.is_some();
    let multi_count = post.images.len();
    let photo_id = event.id.to_hex();
    let photo_addr = crate::utils::nips::nip19_urls::note_route_id_with_kind(
        &photo_id,
        Some(&post.author),
        Some(event.kind),
    );

    rsx! {
        Link {
            to: Route::AddressViewer { address: photo_addr },
            class: "relative block aspect-square overflow-hidden bg-muted rounded-md group focus:outline-hidden focus:ring-2 focus:ring-primary",
            crate::components::ResilientImage {
                url: first.url.clone(),
                alt: first.alt.clone().unwrap_or_else(|| "Photo".to_string()),
                dim: first.dim,
                blurhash: first.blurhash.clone(),
                thumbhash: first.thumbhash.clone(),
                fallbacks: first.fallbacks.clone(),
                sha256: first.sha256.clone(),
                author_pubkey: Some(post.author.clone()),
                container_class: "w-full h-full".to_string(),
                class: if has_cw {
                    "w-full h-full object-cover blur-xl scale-110 transition-transform duration-300".to_string()
                } else {
                    "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string()
                },
                reserve_aspect: false,
            }
            if multi_count > 1 {
                span { class: "absolute top-1.5 right-1.5 px-1.5 py-0.5 rounded-full bg-black/70 text-white text-[10px] font-semibold flex items-center gap-0.5 backdrop-blur-xs",
                    LayersIcon { class: "w-3 h-3".to_string() }
                    span { "{multi_count}" }
                }
            }
            if has_cw {
                span { class: "absolute bottom-1.5 left-1.5 px-1.5 py-0.5 rounded-full bg-black/75 text-white text-[10px] font-medium",
                    "Sensitive"
                }
            }
        }
    }
}

#[component]
pub(crate) fn VertsVideoCard(
    event: NostrEvent,
    #[props(default)] on_open: Option<EventHandler<()>>,
) -> Element {
    rsx! {
        crate::components::video::VertsGridCard {
            event,
            show_wot_cue: false,
            show_author: false,
            on_open,
        }
    }
}

#[component]
pub(crate) fn ZapEntryCard(
    event: NostrEvent,
    profile_pubkey: PublicKey,
    show_recipient: bool,
) -> Element {
    let _lnurl_ver = crate::services::payments::lnurl::LNURL_PUBKEY_VERSION();
    let verified_zap = if show_recipient {
        crate::services::aggregation::verified_zap_sent_by(&event, &profile_pubkey)
    } else {
        crate::services::aggregation::verified_zap_for_profile(&event, &profile_pubkey)
    };
    let is_verified_receipt = verified_zap.is_some();
    let zap_amount = verified_zap.as_ref().map(|zap| zap.amount_sats());

    let zap_request_event = dip03::parse_description_event(&event);
    let anon_kind = zap_request_event
        .as_ref()
        .map(dip03::classify_anon)
        .unwrap_or(dip03::AnonKind::None);
    let is_private_zap = matches!(anon_kind, dip03::AnonKind::Private(_));
    let is_anonymous_zap = matches!(anon_kind, dip03::AnonKind::Anonymous);

    let current_signer = crate::stores::signer::get_signer();
    let current_user_pk = crate::stores::auth_store::get_pubkey()
        .and_then(|hex| PublicKey::from_hex(&hex).ok());
    let is_relevant_to_signer = match (
        current_signer.as_ref(),
        current_user_pk,
        zap_request_event.as_ref(),
    ) {
        (Some(_), Some(my_pk), Some(_)) if my_pk == profile_pubkey => true,
        (Some(crate::stores::signer::SignerType::Keys(keys)), _, Some(req)) => {
            dip03::is_sent_by_local_keys(keys, req)
        }
        _ => false,
    };
    let can_decrypt_private =
        !show_recipient && is_verified_receipt && is_private_zap && is_relevant_to_signer;

    let private_zap_resolved = use_signal(|| None::<dip03::DecryptedPrivateZap>);
    let private_zap_failed = use_signal(|| false);
    let decrypt_guard = crate::hooks::use_stale_guard::use_stale_guard();
    {
        let mut resolved_sig = private_zap_resolved;
        let mut failed_sig = private_zap_failed;
        let decrypt_key = (
            can_decrypt_private,
            current_user_pk,
            zap_request_event.clone(),
        );
        use_effect(use_reactive(
            &decrypt_key,
            move |(can_decrypt, _pk, zap_request_opt)| {
                let stamp = decrypt_guard.bump();
                if resolved_sig.peek().is_some() {
                    resolved_sig.set(None);
                }
                if *failed_sig.peek() {
                    failed_sig.set(false);
                }
                if !can_decrypt {
                    return;
                }
                let Some(zap_request) = zap_request_opt else {
                    return;
                };
                if !matches!(
                    dip03::classify_anon(&zap_request),
                    dip03::AnonKind::Private(_)
                ) {
                    return;
                }
                let session_gen = crate::stores::auth_store::session_generation();
                spawn(async move {
                    match dip03::decrypt_private_zap(&zap_request).await {
                        Ok(decrypted) => {
                            if !decrypt_guard.is_stale(stamp)
                                && crate::stores::auth_store::session_current(session_gen)
                            {
                                resolved_sig.set(Some(decrypted));
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to decrypt private zap: {}", e);
                            if !decrypt_guard.is_stale(stamp)
                                && crate::stores::auth_store::session_current(session_gen)
                            {
                                failed_sig.set(true);
                            }
                        }
                    }
                });
            },
        ));
    }

    let linked_pubkey = if show_recipient {
        event.tags.iter().find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|s| s.as_str()) == Some("p") && slice.len() > 1 {
                PublicKey::from_hex(slice[1].as_str()).ok()
            } else {
                None
            }
        })
    } else {
        event.tags.iter().find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|s| s.as_str()) == Some("P") && slice.len() > 1 {
                PublicKey::from_hex(slice[1].as_str()).ok()
            } else {
                None
            }
        })
    };
    let identity_pubkey = if show_recipient || (!is_private_zap && !is_anonymous_zap) {
        linked_pubkey
    } else {
        private_zap_resolved.read().as_ref().map(|d| d.sender_pubkey)
    };
    let private_pending = can_decrypt_private
        && private_zap_resolved.read().is_none()
        && !*private_zap_failed.read();

    let public_message: Option<String> = event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("description") && slice.len() > 1 {
            let description = slice[1].as_str();
            let content = serde_json::from_str::<serde_json::Value>(description)
                .ok()
                .and_then(|value| {
                    value.get("content").and_then(|c| c.as_str()).map(String::from)
                });
            content.or_else(|| {
                (!description.trim_start_matches('{').starts_with('{'))
                    .then(|| description.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
        } else {
            None
        }
    });
    let zap_message: Option<String> = if !show_recipient {
        if let Some(decrypted) = private_zap_resolved.read().as_ref() {
            decrypted.message.clone()
        } else if is_private_zap {
            None
        } else if is_anonymous_zap {
            public_message.or_else(|| {
                let content = event.content.trim();
                (!content.is_empty()).then(|| content.to_string())
            })
        } else {
            public_message
        }
    } else {
        public_message
    };
    let profile_hex = identity_pubkey.as_ref().map(|pk| pk.to_hex());
    let profile_sig = use_author_metadata(profile_hex.clone().unwrap_or_default());
    let display_name = profile_sig
        .read()
        .as_ref()
        .map(|m| get_display_name(m, profile_hex.as_deref().unwrap_or("")))
        .unwrap_or_else(|| {
            if private_pending {
                "Private zap".to_string()
            } else if !show_recipient && (is_anonymous_zap || is_private_zap) {
                "Anonymous".to_string()
            } else {
                profile_hex
                    .as_deref()
                    .map(format_npub_short)
                    .unwrap_or_else(|| "Anonymous".to_string())
            }
        });
    let profile_picture = profile_sig
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let amount_str = zap_amount.map(|a| format!("{} sats", a)).unwrap_or_default();
    let profile_route = profile_hex
        .as_deref()
        .map(|h| Route::AddressViewer {
            address: profile_route_id(h),
        });
    let relative_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    rsx! {
        div { class: "flex items-start gap-3 p-4 hover:bg-accent/25 transition",
            if let Some(route) = profile_route.clone() {
                Link { to: route, class: "shrink-0",
                    if let Some(ref pic) = profile_picture {
                        img {
                            class: "w-10 h-10 rounded-full object-cover",
                            src: "{pic}",
                            alt: if show_recipient { "Zap recipient" } else { "Zap sender" },
                        }
                    } else {
                        div { class: "w-10 h-10 rounded-full bg-muted flex items-center justify-center text-sm font-bold text-muted-foreground",
                            "{display_name.chars().next().unwrap_or('?').to_uppercase()}"
                        }
                    }
                }
            } else if let Some(ref pic) = profile_picture {
                img {
                    class: "w-10 h-10 rounded-full object-cover shrink-0",
                    src: "{pic}",
                    alt: if show_recipient { "Zap recipient" } else { "Zap sender" },
                }
            } else {
                div { class: "w-10 h-10 rounded-full bg-muted flex items-center justify-center text-sm font-bold text-muted-foreground shrink-0",
                    "{display_name.chars().next().unwrap_or('?').to_uppercase()}"
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        if let Some(route) = profile_route {
                            Link {
                                to: route,
                                class: "font-semibold text-sm truncate hover:underline",
                                "{display_name}"
                            }
                        } else {
                            span { class: "font-semibold text-sm truncate", "{display_name}" }
                        }
                        if !show_recipient && is_private_zap {
                            span {
                                class: "inline-flex items-center gap-1 text-[11px] px-1.5 py-0.5 rounded-full bg-accent text-muted-foreground shrink-0",
                                LockIcon { class: "w-3 h-3".to_string() }
                                if private_pending { "Decrypting…" } else { "Private" }
                            }
                        }
                    }
                    if !amount_str.is_empty() {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 font-bold text-xs shrink-0",
                            ZapIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "{amount_str}" }
                        }
                    }
                }
                if let Some(msg) = zap_message {
                    if !msg.is_empty() {
                        p { class: "text-sm text-foreground/85 mt-1 line-clamp-2 break-words", "{msg}" }
                    }
                }
                p { class: "text-xs text-muted-foreground mt-1 flex items-center gap-1",
                    if zap_amount.is_some() {
                        CheckIcon { class: "w-3 h-3 text-emerald-500 shrink-0".to_string() }
                    }
                    span { "{relative_time}" }
                }
            }
        }
    }
}
