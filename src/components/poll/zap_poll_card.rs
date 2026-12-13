//! Read-side card for experimental zap polls.

use crate::components::{AuthorHeader, RichContent, SensitiveGuard};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::utils::format::{format_relative_time_or, format_sats_compact, truncate_pubkey};
use crate::utils::nips::{nip36, zap_poll::ZapPoll};
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostr_sdk::prelude::Event;

fn bounds_hint(min: Option<u64>, max: Option<u64>) -> String {
    match (min, max) {
        (Some(min), Some(max)) if min == max => format!("Zap {min} sats"),
        (Some(min), Some(max)) => format!("Zap between {min} and {max} sats"),
        (Some(min), None) => format!("Zap at least {min} sats"),
        (None, Some(max)) => format!("Zap at most {max} sats"),
        (None, None) => "Zap any amount".to_string(),
    }
}

#[component]
pub fn ZapPollCard(
    event: Event,
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = None)] replies_count: Option<usize>,
) -> Element {
    let nav = use_navigator();
    let author_pubkey = event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let time_ago = format_relative_time_or(event.created_at.as_secs(), "now");

    let address = crate::utils::nips::nip19_urls::note_route_id_with_kind(
        &event.id.to_hex(),
        Some(&author_pubkey),
        Some(event.kind),
    );
    let address_click = address.clone();
    let address_key = address;

    let content_warning = nip36::get_content_warning(&event.tags);
    let parsed_poll = ZapPoll::from_event(&event);
    let now_secs = crate::platform::timestamp::now_secs();

    let replies = replies_count.unwrap_or_else(|| precomputed_counts.as_ref().map_or(0, |c| c.replies));
    let reposts = precomputed_counts.as_ref().map_or(0, |c| c.reposts);
    let zap_sats = precomputed_counts.as_ref().map_or(0, |c| c.zap_amount_sats);

    rsx! {
        div {
            role: "link",
            tabindex: "0",
            "data-card-root": "",
            class: "p-4 hover:bg-accent/50 transition border-b border-border cursor-pointer",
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
                nav.push(Route::AddressViewer {
                    address: address_click.clone(),
                });
            },
            onkeydown: move |evt: KeyboardEvent| {
                if !matches!(evt.key(), Key::Enter) {
                    return;
                }
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        evt.data.as_web_event().as_ref(),
                        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
                    ) {
                        return;
                    }
                }
                evt.prevent_default();
                nav.push(Route::AddressViewer {
                    address: address_key.clone(),
                });
            },
            div { class: "mb-3",
                AuthorHeader {
                    pubkey: author_pubkey,
                    name: author_name,
                    picture: author_picture,
                    span { class: "text-muted-foreground text-sm", "{time_ago}" }
                }
            }
            SensitiveGuard { reason: content_warning,
                match parsed_poll {
                    Some(poll) => {
                        let is_closed = !poll.is_open(now_secs);
                        let hint = bounds_hint(poll.value_minimum, poll.value_maximum);
                        rsx! {
                            div { class: "mb-3",
                                div { class: "text-lg font-medium mb-2 break-words",
                                    RichContent {
                                        content: event.content.clone(),
                                        tags: event.tags.iter().cloned().collect(),
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                    span { class: "px-2 py-1 rounded bg-amber-500/15 text-amber-600 dark:text-amber-400 font-medium",
                                        "Zap Poll"
                                    }
                                    span { "{hint}" }
                                    if is_closed {
                                        span { class: "px-2 py-0.5 rounded bg-muted text-muted-foreground font-medium",
                                            "Closed"
                                        }
                                    }
                                }
                            }
                            div { class: "space-y-2 mb-3",
                                for option in poll.options.iter() {
                                    div {
                                        key: "{option.index}",
                                        class: "p-3 rounded-lg border border-border bg-card/50 flex items-center justify-between gap-3",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            span { class: "text-xs font-mono text-muted-foreground shrink-0",
                                                "#{option.index}"
                                            }
                                            span { class: "break-words", "{option.label}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    None => rsx! {
                        div { class: "mb-3 space-y-2",
                            p { class: "text-sm text-muted-foreground italic",
                                "This zap poll cannot be read"
                            }
                            if !event.content.is_empty() {
                                div { class: "text-base break-words",
                                    RichContent {
                                        content: event.content.clone(),
                                        tags: event.tags.iter().cloned().collect(),
                                    }
                                }
                            }
                        }
                    },
                }
            }
            div { class: "flex items-center gap-4 text-xs text-muted-foreground mt-2",
                span { "{replies} replies" }
                span { "{reposts} reposts" }
                span { "{format_sats_compact(zap_sats)} sats" }
            }
        }
    }
}
