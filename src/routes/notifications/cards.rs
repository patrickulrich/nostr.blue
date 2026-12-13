use super::NotificationType;
use crate::components::icons::LockIcon;
use crate::components::{
    ArticleCard, NoteCard, PhotoCard, PollCard, VideoCard, VoiceMessageCard,
};
use crate::routes::Route;
use crate::services::payments::lnurl;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::nips::dip03;
use crate::utils::nips::nip57_verify::{self, ZapError, ZapExpectation};
use dioxus::prelude::*;
use futures::join;
use nostr_sdk::prelude::{Event as NostrEvent, Filter};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

fn route_for_event(event: &NostrEvent) -> Route {
    crate::utils::route_for_kind::route_for_event(event)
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


pub(super) fn render_notification(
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
    }
}
#[component]
fn ReactionNotification(
    event: NostrEvent,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut reacted_post = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut hidden = use_signal(|| false);
    let reactor_pubkey = event.pubkey.to_string();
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
    let reactor_pubkey_for_effect = reactor_pubkey.clone();
    let reactor_pubkey_for_display = reactor_pubkey.clone();
    let reactor_pubkey_for_avatar = reactor_pubkey.clone();
    let reactor_pubkey_for_link = reactor_pubkey.clone();
    let reacted_eid_for_link = reacted_event_id.clone();
    let validated_reacted_eid = reacted_eid_for_link
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pubkey_for_verify = auth_store::get_pubkey().unwrap_or_default();
    use_effect(move || {
        let pubkey = reactor_pubkey_for_effect.clone();
        let event_id = reacted_event_id.clone();
        let my_pk = my_pubkey_for_verify.clone();
        spawn(async move {
            let profile_fut = async {
                if let Ok(p) = profiles::fetch_profile(pubkey).await {
                    profile.set(Some(p));
                }
            };
            let post_fut = async {
                if let Some(eid) = event_id {
                    if let Some(cached) =
                        crate::stores::notification_event_cache::get_cached_referenced_event(&eid)
                    {
                        if cached.pubkey.to_hex() != my_pk {
                            hidden.set(true);
                        } else {
                            reacted_post.set(Some(cached));
                        }
                    } else if let Ok(event_id) = nostr::event::EventId::from_hex(&eid) {
                        let filter = Filter::new().id(event_id).limit(1);
                        match nostr_client::fetch_events_aggregated(
                            filter,
                            Duration::from_secs(10),
                        )
                        .await
                        {
                            Ok(events) => {
                                if let Some(original_event) = events.into_iter().next() {
                                    if original_event.pubkey.to_hex() != my_pk {
                                        hidden.set(true);
                                    } else {
                                        reacted_post.set(Some(original_event));
                                    }
                                }
                            }
                            Err(e) => {
                                log::error!("Failed to fetch referenced event: {}", e)
                            }
                        }
                    }
                }
            };
            join!(profile_fut, post_fut);
            loading.set(false);
        });
    });
    if *hidden.read() {
        return rsx! {};
    }
    let display_name = profile
        .read()
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&reactor_pubkey_for_display));
    let avatar_url = profile
        .read()
        .as_ref()
        .map(|p| p.get_avatar_url())
        .unwrap_or_else(|| {
            format!(
                "https://api.dicebear.com/7.x/identicon/svg?seed={}",
                reactor_pubkey_for_avatar,
            )
        });
    let post_route = reacted_post
        .read()
        .as_ref()
        .map(route_for_event);
    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&reactor_pubkey_for_link),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    img {
                        src: "{avatar_url}",
                        alt: "{display_name}",
                        class: "w-10 h-10 rounded-full object-cover shrink-0",
                    }
                }
                div { class: "flex items-center gap-2 text-sm",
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
                            address: crate::utils::nips::nip19_urls::profile_route_id(&reactor_pubkey_for_link),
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
            if let Some(post) = reacted_post.read().as_ref() {
                div { class: "ml-13 mt-2",
                    EventCard {
                        event: post.clone(),
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            } else if *loading.read() {
                div { class: "ml-13 mt-2 text-sm text-muted-foreground", "Loading post..." }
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
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut reposted_post = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut hidden = use_signal(|| false);
    let reposter_pubkey = event.pubkey.to_string();
    let reposted_event_id = event
        .tags
        .iter()
        .find(|tag| {
            tag.single_letter_tag()
                == nostr::filter::SingleLetterTag::from_char('e').ok()
        })
        .and_then(|tag| tag.content())
        .map(|s| s.to_string());
    let reposter_pubkey_for_effect = reposter_pubkey.clone();
    let reposter_pubkey_for_display = reposter_pubkey.clone();
    let reposter_pubkey_for_avatar = reposter_pubkey.clone();
    let reposter_pubkey_for_link = reposter_pubkey.clone();
    let reposted_eid_for_link = reposted_event_id.clone();
    let validated_reposted_eid = reposted_eid_for_link
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pubkey_for_verify = auth_store::get_pubkey().unwrap_or_default();
    use_effect(move || {
        let pubkey = reposter_pubkey_for_effect.clone();
        let event_id = reposted_event_id.clone();
        let my_pk = my_pubkey_for_verify.clone();
        spawn(async move {
            let profile_fut = async {
                if let Ok(p) = profiles::fetch_profile(pubkey).await {
                    profile.set(Some(p));
                }
            };
            let post_fut = async {
                if let Some(eid) = event_id {
                    if let Some(cached) =
                        crate::stores::notification_event_cache::get_cached_referenced_event(&eid)
                    {
                        if cached.pubkey.to_hex() != my_pk {
                            hidden.set(true);
                        } else {
                            reposted_post.set(Some(cached));
                        }
                    } else if let Ok(event_id) = nostr::event::EventId::from_hex(&eid) {
                        let filter = Filter::new().id(event_id).limit(1);
                        match nostr_client::fetch_events_aggregated(
                            filter,
                            Duration::from_secs(10),
                        )
                        .await
                        {
                            Ok(events) => {
                                if let Some(original_event) = events.into_iter().next() {
                                    if original_event.pubkey.to_hex() != my_pk {
                                        hidden.set(true);
                                    } else {
                                        reposted_post.set(Some(original_event));
                                    }
                                }
                            }
                            Err(e) => {
                                log::error!("Failed to fetch referenced event: {}", e)
                            }
                        }
                    }
                }
            };
            join!(profile_fut, post_fut);
            loading.set(false);
        });
    });
    if *hidden.read() {
        return rsx! {};
    }
    let display_name = profile
        .read()
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&reposter_pubkey_for_display));
    let avatar_url = profile
        .read()
        .as_ref()
        .map(|p| p.get_avatar_url())
        .unwrap_or_else(|| {
            format!(
                "https://api.dicebear.com/7.x/identicon/svg?seed={}",
                reposter_pubkey_for_avatar,
            )
        });
    let post_route = reposted_post
        .read()
        .as_ref()
        .map(route_for_event);
    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey_for_link),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    img {
                        src: "{avatar_url}",
                        alt: "{display_name}",
                        class: "w-10 h-10 rounded-full object-cover shrink-0",
                    }
                }
                div { class: "flex items-center gap-2 text-sm",
                    span { class: "text-green-500 text-2xl", "🔁" }
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey_for_link),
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
            if let Some(post) = reposted_post.read().as_ref() {
                div { class: "ml-13 mt-2",
                    EventCard {
                        event: post.clone(),
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            } else if *loading.read() {
                div { class: "ml-13 mt-2 text-sm text-muted-foreground", "Loading post..." }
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
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut zapped_post = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    // The receipt is remote input: it is verified before any amount or
    // identity from it is shown (`utils::nips::nip57_verify`). A receipt that
    // fails verification outright is a forgery and is hidden; one whose
    // recipient is not resolved yet is shown once the key is known — this
    // read re-renders the notification when a provider key resolves.
    let _lnurl_keys = lnurl::LNURL_PUBKEY_VERSION();
    let verification = nip57_verify::verify_zap_receipt(&event, &ZapExpectation::default());
    if let Err(ZapError::UnboundSigner) = &verification {
        if let Some(recipient) = nip57_verify::zap_receipt_recipient(&event) {
            lnurl::request_lnurl_pubkey_resolution(&recipient);
        }
    }
    let forged = matches!(&verification, Err(e) if *e != ZapError::UnboundSigner);
    let verified = verification.ok();
    let mut hidden = use_signal(|| forged);
    let private_zap_resolved = use_signal(|| None::<dip03::DecryptedPrivateZap>);
    let private_zap_failed = use_signal(|| false);
    let zap_request_event = dip03::parse_description_event(&event);
    let anon_kind = zap_request_event
        .as_ref()
        .map(dip03::classify_anon)
        .unwrap_or(dip03::AnonKind::None);
    let is_private_zap = matches!(anon_kind, dip03::AnonKind::Private(_));
    let is_anonymous_zap = matches!(anon_kind, dip03::AnonKind::Anonymous);
    // For anon/private zaps the description pubkey is an ephemeral key — never
    // treat it as the sender identity (empty string keeps downstream links inert).
    // The identity only ever comes from a verified receipt; the receipt's own
    // pubkey is the LNURL provider's and is never shown as the zapper.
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
    let zapper_pubkey_for_effect = zapper_pubkey.clone();
    let zapper_pubkey_for_display = zapper_pubkey.clone();
    let zapper_pubkey_for_avatar = zapper_pubkey.clone();
    let zapper_pubkey_for_link = zapper_pubkey.clone();
    let zapped_eid_for_link = zapped_event_id.clone();
    let validated_zapped_eid = zapped_eid_for_link
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pubkey_for_verify = auth_store::get_pubkey().unwrap_or_default();
    // Anon/private zaps carry an ephemeral description pubkey — fetching its
    // profile would pollute the indexer queue with a throwaway key.
    let fetch_zapper_profile = !is_private_zap && !is_anonymous_zap;
    use_effect(move || {
        let pubkey = zapper_pubkey_for_effect.clone();
        let event_id = zapped_event_id.clone();
        let my_pk = my_pubkey_for_verify.clone();
        spawn(async move {
            let profile_fut = async {
                if fetch_zapper_profile {
                    if let Ok(p) = profiles::fetch_profile(pubkey).await {
                        profile.set(Some(p));
                    }
                }
            };
            let post_fut = async {
                if let Some(eid) = event_id {
                    if let Some(cached) =
                        crate::stores::notification_event_cache::get_cached_referenced_event(&eid)
                    {
                        if cached.pubkey.to_hex() != my_pk {
                            hidden.set(true);
                        } else {
                            zapped_post.set(Some(cached));
                        }
                    } else if let Ok(event_id) = nostr::event::EventId::from_hex(&eid) {
                        let filter = Filter::new().id(event_id).limit(1);
                        match nostr_client::fetch_events_aggregated(
                            filter,
                            Duration::from_secs(10),
                        )
                        .await
                        {
                            Ok(events) => {
                                if let Some(original_event) = events.into_iter().next() {
                                    if original_event.pubkey.to_hex() != my_pk {
                                        hidden.set(true);
                                    } else {
                                        zapped_post.set(Some(original_event));
                                    }
                                }
                            }
                            Err(e) => {
                                log::error!("Failed to fetch referenced event: {}", e)
                            }
                        }
                    }
                }
            };
            join!(profile_fut, post_fut);
            loading.set(false);
        });
    });
    // DIP-03 private zap: decrypt the anon payload to recover the sender
    // identity + private message. Runs once per notification; the dip03
    // cache prevents repeated signer prompts across re-renders.
    {
        let zap_request_for_decrypt = zap_request_event.clone();
        let mut resolved_sig = private_zap_resolved;
        let mut failed_sig = private_zap_failed;
        let mut profile_sig = profile;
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
                        let sender_pubkey = decrypted.sender_pubkey.to_string();
                        resolved_sig.set(Some(decrypted));
                        if let Ok(p) = profiles::fetch_profile(sender_pubkey).await {
                            profile_sig.set(Some(p));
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
    if *hidden.read() {
        return rsx! {};
    }
    let private_resolved = private_zap_resolved.read().is_some();
    // Named mode is only reached for private zaps once the decrypt resolved,
    // so the profile links must target the *revealed* sender — the
    // pre-decrypt `zapper_pubkey` placeholder is an empty string for
    // anon/private zaps and would navigate to a broken route.
    let zapper_link_pubkey = private_zap_resolved
        .read()
        .as_ref()
        .map(|dec| dec.sender_pubkey.to_hex())
        .unwrap_or_else(|| zapper_pubkey_for_link.clone());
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
    let display_name = profile
        .read()
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&zapper_pubkey_for_display));
    let avatar_url = profile
        .read()
        .as_ref()
        .map(|p| p.get_avatar_url())
        .unwrap_or_else(|| {
            format!(
                "https://api.dicebear.com/7.x/identicon/svg?seed={}",
                zapper_pubkey_for_avatar,
            )
        });
    let post_route = zapped_post
        .read()
        .as_ref()
        .map(route_for_event);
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
                                img {
                                    src: "{avatar_url}",
                                    alt: "{display_name}",
                                    class: "w-10 h-10 rounded-full object-cover shrink-0",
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
                if let Some(post) = zapped_post.read().as_ref() {
                    div { class: "ml-13 mt-2",
                        EventCard {
                            event: post.clone(),
                            collapsible: true,
                            cached_muted_posts: cached_muted_posts.clone(),
                            cached_blocked_users: cached_blocked_users.clone(),
                            cached_muted_words: cached_muted_words.clone(),
                        }
                    }
                } else if *loading.read() {
                    div { class: "ml-13 mt-2 text-sm text-muted-foreground", "Loading post..." }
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
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut quoted_post = use_signal(|| None::<NostrEvent>);
    let mut loading = use_signal(|| true);
    let mut hidden = use_signal(|| false);
    let quoter_pubkey = event.pubkey.to_string();
    let quoted_event_id = event.tags.iter().find_map(|tag| {
        if let Ok(nostr::nips::nip18::Nip18Tag::Quote { id, .. }) =
            nostr::nips::nip18::Nip18Tag::try_from(tag)
        {
            Some(id.to_hex())
        } else {
            None
        }
    });
    let quoter_pubkey_for_effect = quoter_pubkey.clone();
    let quoter_pubkey_for_display = quoter_pubkey.clone();
    let quoter_pubkey_for_avatar = quoter_pubkey.clone();
    let quoter_pubkey_for_link = quoter_pubkey.clone();
    let validated_quoted_eid = quoted_event_id
        .as_ref()
        .filter(|eid| nostr::event::EventId::from_hex(eid).is_ok())
        .cloned();
    let my_pubkey_for_verify = auth_store::get_pubkey().unwrap_or_default();
    use_effect(move || {
        let pubkey = quoter_pubkey_for_effect.clone();
        let event_id = quoted_event_id.clone();
        let my_pk = my_pubkey_for_verify.clone();
        spawn(async move {
            let profile_fut = async {
                if let Ok(p) = profiles::fetch_profile(pubkey).await {
                    profile.set(Some(p));
                }
            };
            let post_fut = async {
                if let Some(eid) = event_id {
                    if let Some(cached) =
                        crate::stores::notification_event_cache::get_cached_referenced_event(&eid)
                    {
                        if cached.pubkey.to_hex() != my_pk {
                            hidden.set(true);
                        } else {
                            quoted_post.set(Some(cached));
                        }
                    } else if let Ok(event_id) = nostr::event::EventId::from_hex(&eid) {
                        let filter = Filter::new().id(event_id).limit(1);
                        match nostr_client::fetch_events_aggregated(
                            filter,
                            Duration::from_secs(10),
                        )
                        .await
                        {
                            Ok(events) => {
                                if let Some(original_event) = events.into_iter().next() {
                                    if original_event.pubkey.to_hex() != my_pk {
                                        hidden.set(true);
                                    } else {
                                        quoted_post.set(Some(original_event));
                                    }
                                }
                            }
                            Err(e) => {
                                log::error!("Failed to fetch referenced event: {}", e)
                            }
                        }
                    }
                }
            };
            join!(profile_fut, post_fut);
            loading.set(false);
        });
    });
    if *hidden.read() {
        return rsx! {};
    }
    let display_name = profile
        .read()
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&quoter_pubkey_for_display));
    let avatar_url = profile
        .read()
        .as_ref()
        .map(|p| p.get_avatar_url())
        .unwrap_or_else(|| {
            format!(
                "https://api.dicebear.com/7.x/identicon/svg?seed={}",
                quoter_pubkey_for_avatar,
            )
        });
    let post_route = quoted_post
        .read()
        .as_ref()
        .map(route_for_event);
    rsx! {
        div { class: "p-4 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-3 mb-2",
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&quoter_pubkey_for_link),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    img {
                        src: "{avatar_url}",
                        alt: "{display_name}",
                        class: "w-10 h-10 rounded-full object-cover shrink-0",
                    }
                }
                div { class: "flex items-center gap-2 text-sm",
                    span { class: "text-blue-500 text-2xl", "📝" }
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&quoter_pubkey_for_link),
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
            if let Some(post) = quoted_post.read().as_ref() {
                div { class: "ml-13 mt-2",
                    EventCard {
                        event: post.clone(),
                        collapsible: true,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                    }
                }
            } else if *loading.read() {
                div { class: "ml-13 mt-2 text-sm text-muted-foreground", "Loading post..." }
            }
        }
    }
}
