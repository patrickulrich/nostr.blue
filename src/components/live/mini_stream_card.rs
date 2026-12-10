use crate::components::StreamStatus;
use crate::routes::Route;
use crate::stores::nostr_client::CLIENT_INITIALIZED;
use crate::stores::profiles;
use crate::utils::nip53::{extract_live_event_host, parse_nip53_live_event};
use crate::utils::time::format_time_ago;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Coordinate, ToBech32};
use nostr_sdk::prelude::{Event as NostrEvent, Kind};
#[derive(Clone, Debug)]
pub struct LiveStreamMeta {
    pub d_tag: String,
    pub title: Option<String>,
    pub image: Option<String>,
    pub status: StreamStatus,
    pub current_participants: Option<u64>,
    /// The host pubkey from p tag with Host marker (case-insensitive)
    pub host_pubkey: Option<String>,
    /// Whether the host has a valid proof signature per NIP-53
    pub host_verified: bool,
}
/// Parse NIP-53 Kind 30311 live streaming event into MiniLiveStreamCard's meta format
fn parse_live_stream_event(event: &NostrEvent) -> Option<LiveStreamMeta> {
    let live_event = parse_nip53_live_event(event)?;
    let host = extract_live_event_host(event, &live_event);
    let host_pubkey = host.as_ref().map(|h| h.public_key.clone());
    let host_verified = host.as_ref().map(|h| h.is_verified).unwrap_or(false);
    let raw_status = live_event
        .status
        .as_ref()
        .map(StreamStatus::from)
        .unwrap_or(StreamStatus::Planned);
    let effective_status = StreamStatus::effective_status(raw_status, event.created_at);
    Some(LiveStreamMeta {
        d_tag: live_event.id,
        title: live_event.title,
        image: live_event.image.map(|url| url.to_string()),
        status: effective_status,
        current_participants: live_event.current_participants,
        host_pubkey,
        host_verified,
    })
}
#[component]
pub fn MiniLiveStreamCard(event: NostrEvent) -> Element {
    let stream_meta = match parse_live_stream_event(&event) {
        Some(meta) => meta,
        None => {
            return rsx! {
                div { class: "hidden" }
            };
        }
    };
    let author_pubkey = stream_meta
        .host_pubkey
        .clone()
        .unwrap_or_else(|| event.pubkey.to_string());
    let host_verified = stream_meta.host_verified;
    let coord = Coordinate::new(Kind::from(30311), event.pubkey).identifier(&stream_meta.d_tag);
    let naddr = coord
        .to_bech32()
        .unwrap_or_else(|_| format!("30311:{}:{}", event.pubkey, stream_meta.d_tag));
    let author_metadata = {
        let cache = profiles::PROFILE_CACHE.read();
        cache.peek(&author_pubkey).map(|profile| {
            let mut metadata = nostr::nips::nip01::Metadata::new();
            if let Some(name) = &profile.name {
                metadata = metadata.name(name);
            }
            if let Some(display_name) = &profile.display_name {
                metadata = metadata.display_name(display_name);
            }
            if let Some(picture) = &profile.picture {
                if let Ok(url) = nostr::types::url::Url::parse(picture) {
                    metadata = metadata.picture(url);
                }
            }
            metadata
        })
    };
    use_effect(use_reactive(
        (&author_pubkey, &*CLIENT_INITIALIZED.read()),
        move |(pk, client_initialized)| {
            if !client_initialized {
                return;
            }
            spawn(async move {
                let _ = profiles::fetch_profile(pk.clone()).await;
            });
        },
    ));
    let display_name = author_metadata
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    rsx! {
        div { class: "group cursor-pointer",
            Link {
                to: Route::AddressViewer {
                    address: naddr.clone(),
                },
                div { class: "relative aspect-video bg-muted rounded-lg overflow-hidden mb-3",
                    if let Some(img_url) = &stream_meta.image {
                        img {
                            src: "{img_url}",
                            alt: "{stream_meta.title.as_deref().unwrap_or(\"Live Stream\")}",
                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-gray-800",
                            crate::components::icons::VideoCameraAlt2Icon { class: "w-12 h-12 text-gray-600".to_string() }
                        }
                    }
                    if stream_meta.status == StreamStatus::Live {
                        div { class: "absolute top-2 left-2 bg-red-600 text-white text-xs font-bold px-2 py-1 rounded flex items-center gap-1",
                            div { class: "w-1.5 h-1.5 bg-white rounded-full animate-pulse" }
                            "LIVE"
                        }
                    } else if stream_meta.status == StreamStatus::Planned {
                        div { class: "absolute top-2 left-2 bg-blue-600 text-white text-xs font-bold px-2 py-1 rounded",
                            "UPCOMING"
                        }
                    }
                    if stream_meta.status == StreamStatus::Live {
                        if let Some(viewers) = stream_meta.current_participants {
                            div { class: "absolute bottom-2 right-2 bg-black/80 text-white text-xs px-2 py-1 rounded flex items-center gap-1",
                                crate::components::icons::MiniStreamCardIcon { class: "w-3 h-3".to_string() }
                                "{viewers}"
                            }
                        }
                    }
                }
                div {
                    if let Some(title) = &stream_meta.title {
                        h3 { class: "font-semibold line-clamp-2 mb-1 group-hover:text-primary transition",
                            "{title}"
                        }
                    }
                    p { class: "text-sm text-muted-foreground mb-1 flex items-center gap-1",
                        "{display_name}"
                        if host_verified {
                            span {
                                class: "text-green-500",
                                title: "Verified host",
                                crate::components::icons::CheckCircleSolidIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "{format_time_ago(event.created_at.as_secs())}"
                    }
                }
            }
        }
    }
}
