use crate::components::rich_content::mentions::{MentionRenderer, TextLinkMention};
use crate::components::viewers::profile::types::{format_timestamp, get_display_name};
use crate::stores::profiles;
use crate::utils::content_parser::{parse_content, ContentToken};
use crate::utils::nips::dip03;
use crate::utils::video_kinds::video_event_meta;
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;

pub(crate) fn render_bio_content(about: &str) -> Element {
    let tokens = parse_content(about, &[]);
    let mut elements: Vec<Element> = Vec::new();
    for (idx, token) in tokens.into_iter().enumerate() {
        let el = match token {
            ContentToken::Text(text) => {
                rsx! { span { key: "{idx}", "{text}" } }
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
                            class: "text-foreground hover:text-muted-foreground underline break-all",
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
                        to: crate::routes::Route::Hashtag { tag: tag.clone() },
                        class: "text-foreground hover:text-muted-foreground font-medium hover:underline",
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
            class: "shrink-0 px-4 py-4 font-semibold hover:bg-accent transition relative",
            onclick: move |e| onclick.call(e),
            span { class: if active { "" } else { "text-muted-foreground" }, "{label}" }
            if active {
                div { class: "absolute bottom-0 left-0 right-0 h-1 bg-blue-500 rounded-t" }
            }
        }
    }
}

#[component]
pub(crate) fn VertsVideoCard(event: NostrEvent) -> Element {
    let video_meta = video_event_meta(&event);
    let mut is_hovering = use_signal(|| false);
    let video_element_id = format!("preview-vert-{}", &event.id.to_hex()[..12]);
    let video_element_id_for_effect = video_element_id.clone();
    use_effect(use_reactive(&*is_hovering.read(), move |hovering| {
        let id = video_element_id_for_effect.clone();
        spawn(async move {
            let action = if hovering { "play" } else { "pause" };
            let js = format!(
                r#"(function() {{ var v = document.getElementById({id}); if (v) {{ if ({action} === "play") {{ v.play().catch(function(){{}}); }} else {{ v.pause(); v.currentTime = 0; }} }} }})()"#,
                id = crate::platform::editor_dom::js_string_literal(&id),
                action = crate::platform::editor_dom::js_string_literal(action),
            );
            let _ = document::eval(&js).await;
        });
    }));
    let video_id = event.id.to_hex();
    let video_src = video_meta.url.as_ref().map(|u| {
        if video_meta.thumbnail.is_none() {
            format!("{}#t=0.1", u)
        } else {
            u.clone()
        }
    });
    rsx! {
        div {
            class: "group cursor-pointer",
            onmouseenter: move |_| is_hovering.set(true),
            onmouseleave: move |_| is_hovering.set(false),
            Link {
                to: crate::routes::Route::VideoDetail {
                    video_id: video_id.clone(),
                },
                div { class: "relative aspect-[9/16] bg-muted rounded-lg overflow-hidden mb-2",
                    if let Some(thumbnail) = &video_meta.thumbnail {
                        img {
                            src: "{thumbnail}",
                            alt: "{video_meta.title.as_deref().unwrap_or(\"Vert\")}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200",
                        }
                    } else if let Some(url) = &video_src {
                        video {
                            id: "{video_element_id}",
                            class: "w-full h-full object-cover",
                            src: "{url}",
                            muted: true,
                            r#loop: true,
                            playsinline: true,
                            preload: "metadata",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-muted",
                            crate::components::icons::VideoIcon { class: "w-8 h-8 text-muted-foreground" }
                        }
                    }
                    div { class: "absolute bottom-2 left-2 bg-black/80 text-white text-xs px-2 py-1 rounded flex items-center gap-1",
                        crate::components::icons::VideoIcon { class: "w-3 h-3" }
                        "Vert"
                    }
                }
                if let Some(title) = &video_meta.title {
                    p { class: "text-sm font-medium line-clamp-2 group-hover:text-primary transition",
                        "{title}"
                    }
                }
            }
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
    // DIP-03: classify the embedded zap request (kind 9734) from `description`.
    let zap_request_event = dip03::parse_description_event(&event);
    let anon_kind = zap_request_event
        .as_ref()
        .map(dip03::classify_anon)
        .unwrap_or(dip03::AnonKind::None);
    let is_private_zap = matches!(anon_kind, dip03::AnonKind::Private(_));
    let is_anonymous_zap = matches!(anon_kind, dip03::AnonKind::Anonymous);

    let private_zap_resolved = use_signal(|| None::<dip03::DecryptedPrivateZap>);
    let private_zap_failed = use_signal(|| false);
    {
        let zap_request_for_decrypt = zap_request_event.clone();
        let mut resolved_sig = private_zap_resolved;
        let mut failed_sig = private_zap_failed;
        use_effect(move || {
            // Only the Received tab resolves senders; the Sent tab identity is
            // the public `p` tag recipient.
            if show_recipient {
                return;
            }
            let Some(zap_request) = zap_request_for_decrypt.clone() else {
                return;
            };
            if !matches!(
                dip03::classify_anon(&zap_request),
                dip03::AnonKind::Private(_)
            ) {
                return;
            }
            if resolved_sig.peek().is_some() || *failed_sig.peek() {
                return;
            }
            spawn(async move {
                match dip03::decrypt_private_zap(&zap_request).await {
                    Ok(decrypted) => resolved_sig.set(Some(decrypted)),
                    Err(e) => {
                        log::warn!("Failed to decrypt private zap: {}", e);
                        failed_sig.set(true);
                    }
                }
            });
        });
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
    // For received anon/private zaps the `P` tag / description pubkey belong
    // to an ephemeral key — only a successful DIP-03 decrypt reveals the
    // sender identity.
    let identity_pubkey = if show_recipient || (!is_private_zap && !is_anonymous_zap) {
        linked_pubkey
    } else {
        private_zap_resolved.read().as_ref().map(|d| d.sender_pubkey)
    };
    let private_pending = !show_recipient
        && is_private_zap
        && private_zap_resolved.read().is_none()
        && !*private_zap_failed.read();

    // Public zap message: the `content` of the embedded zap request (not the
    // raw description JSON blob).
    let public_message: Option<String> = event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("description") && slice.len() > 1 {
            let description = slice[1].as_str();
            let content = serde_json::from_str::<serde_json::Value>(description)
                .ok()
                .and_then(|value| {
                    value.get("content").and_then(|c| c.as_str()).map(String::from)
                });
            // Malformed JSON: only surface non-JSON strings as-is.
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
            None // pending/failed private zap: nothing to show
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
    let zap_amount = if show_recipient {
        crate::services::aggregation::verified_zap_sent_by(&event, &profile_pubkey)
            .map(|zap| zap.amount_sats())
    } else {
        crate::services::aggregation::verified_zap_for_profile(&event, &profile_pubkey)
            .map(|zap| zap.amount_sats())
    };
    let profile_sig = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let profile_hex = identity_pubkey.as_ref().map(|pk| pk.to_hex());
    {
        let mut ps = profile_sig;
        use_effect(use_reactive((&profile_hex,), move |(pk_hex,)| {
            if let Some(hex) = pk_hex {
                spawn(async move {
                    if let Some(metadata) = profiles::get_profile(&hex) {
                        ps.set(Some(metadata));
                    } else {
                        let _ = profiles::fetch_profile(hex.clone()).await;
                        if let Some(metadata) = profiles::get_profile(&hex) {
                            ps.set(Some(metadata));
                        }
                    }
                });
            }
        }));
    }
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
                    .map(|h| {
                        if h.len() > 12 {
                            format!("{}...{}", &h[..8], &h[h.len() - 4..])
                        } else {
                            h.to_string()
                        }
                    })
                    .unwrap_or_else(|| "Anonymous".to_string())
            }
        });
    let profile_picture = profile_sig
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let amount_str = zap_amount.map(|a| format!("{} sats", a)).unwrap_or_default();
    rsx! {
        div { class: "flex items-start gap-3 p-4 border-b border-border",
            if let Some(pic) = profile_picture {
                img {
                    class: "w-10 h-10 rounded-full",
                    src: "{pic}",
                    alt: if show_recipient { "Zap recipient" } else { "Zap sender" },
                }
            } else {
                div { class: "w-10 h-10 rounded-full bg-muted flex items-center justify-center text-sm font-bold text-muted-foreground",
                    "{display_name.chars().next().unwrap_or('?').to_uppercase()}"
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-2",
                    span { class: "font-semibold text-sm truncate", "{display_name}" }
                    if !show_recipient && is_private_zap {
                        span {
                            class: "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded bg-accent text-muted-foreground shrink-0",
                            crate::components::icons::LockIcon { class: "w-3 h-3".to_string() }
                            if private_pending { "Decrypting..." } else { "Private" }
                        }
                    }
                    if !amount_str.is_empty() {
                        span { class: "text-orange-500 font-bold text-sm", "⚡ {amount_str}" }
                    }
                }
                if let Some(msg) = zap_message {
                    if !msg.is_empty() {
                        p { class: "text-sm text-muted-foreground mt-1 line-clamp-2", "{msg}" }
                    }
                }
                p { class: "text-xs text-muted-foreground mt-1",
                    "{format_timestamp(event.created_at.as_secs())}"
                }
            }
        }
    }
}
