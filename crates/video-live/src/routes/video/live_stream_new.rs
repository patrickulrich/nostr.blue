//! Live Stream Creator Studio (`/videos/live/new`).
//!
//! Creates NIP-53 Kind 30311 live-streaming events with:
//! - Blossom thumbnail upload via `MediaUploader`
//! - Lowercased `#t` tags, Host `p` tag, NIP-31 `alt` tag, and relay hints
//! - Optional scheduled start delay, NIP-36 content warning, NIP-75 Zap Goal link,
//!   NIP-99 Live Shop product coordinate, and 1-click feed announcement note.

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, SegmentedOption,
};
use crate::components::icons::{ChevronDownIcon, ChevronUpIcon, RadioIcon};
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::{live_store, nostr_client};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, EventId, Kind, Tag};
use nostrblue_protocol::nips::nip53::build_stream_naddr;
use url::Url;

#[component]
pub fn LiveStreamNew() -> Element {
    let navigator = navigator();
    let mut title = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut stream_url = use_signal(String::new);
    let mut recording_url = use_signal(String::new);
    let hashtags = use_signal(Vec::<String>::new);
    let mut status = use_signal(|| "live".to_string());
    let mut start_offset_mins = use_signal(|| 60u64);
    let mut custom_relays = use_signal(String::new);
    let mut content_warning = use_signal(String::new);
    let mut goal_event_id = use_signal(String::new);
    let mut product_coord = use_signal(String::new);
    let mut announce_to_feed = use_signal(|| false);
    let mut show_advanced = use_signal(|| false);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);

    let content_hash = use_memo(move || {
        let tags_joined = hashtags.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &summary.read(),
            &image_url.read(),
            &stream_url.read(),
            &recording_url.read(),
            &tags_joined,
            &status.read(),
            &content_warning.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let can_publish = {
        let title_val = title.read();
        let stream_url_val = stream_url.read();
        let status_val = status.read();
        let is_pub = *is_publishing.read();
        let url_ok = if *status_val == "planned" && stream_url_val.trim().is_empty() {
            true
        } else {
            Url::parse(stream_url_val.trim())
                .map(|u| {
                    let scheme = u.scheme();
                    (scheme == "http" || scheme == "https")
                        && u.username().is_empty()
                        && u.password().is_none()
                })
                .unwrap_or(false)
        };
        !title_val.trim().is_empty() && url_ok && !is_pub
    };

    let handle_publish = move |_| {
        if !can_publish {
            return;
        }
        let req = PublishStreamRequest {
            title: title.read().trim().to_string(),
            summary: summary.read().trim().to_string(),
            image_url: image_url.read().trim().to_string(),
            stream_url: stream_url.read().trim().to_string(),
            recording_url: recording_url.read().trim().to_string(),
            hashtags: hashtags.read().clone(),
            status: status.read().clone(),
            start_offset_mins: *start_offset_mins.read(),
            custom_relays: custom_relays.read().clone(),
            content_warning: content_warning.read().trim().to_string(),
            goal_event_id: goal_event_id.read().trim().to_string(),
            product_coord: product_coord.read().trim().to_string(),
            announce_to_feed: *announce_to_feed.read(),
        };
        is_publishing.set(true);
        error_message.set(None);
        spawn(async move {
            match publish_live_stream(req).await {
                Ok(naddr) => {
                    log::info!("Live stream published successfully: {naddr}");
                    unsaved.mark_saved(*content_hash.read());
                    is_publishing.set(false);
                    navigator.push(crate::route_paths::address(&(naddr)));
                }
                Err(e) => {
                    log::error!("Failed to publish live stream: {e}");
                    error_message.set(Some(format!("Failed to publish: {e}")));
                    is_publishing.set(false);
                }
            }
        });
    };

    let submit_label = if *status.read() == "live" {
        "Go Live".to_string()
    } else {
        "Schedule Stream".to_string()
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { RadioIcon { class: "w-4 h-4".to_string() } }),
            action_accent: Some("bg-red-500/12 text-red-600 dark:text-red-400"),
            title: "Live Stream Studio".to_string(),
            subtitle: Some("NIP-53 Kind 30311 · Live broadcast".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::videos_live().into()),
            submit_label,
            submitting_label: "Publishing…".to_string(),
            can_submit: can_publish,
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some("Broadcast Details".to_string()),
                description: Some("Configure your live stream status, title, and HLS playback endpoint.".to_string()),

                div { class: "flex flex-wrap items-center justify-between gap-4",
                    div { class: "space-y-1.5",
                        span { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Broadcast Status"
                        }
                        ComposerSegmentedControl {
                            options: vec![
                                SegmentedOption::new("live", "Live Now"),
                                SegmentedOption::new("planned", "Planned"),
                            ],
                            value: status.read().clone(),
                            on_change: move |v| status.set(v),
                        }
                    }

                    if *status.read() == "planned" {
                        div { class: "min-w-[160px] flex-1 sm:flex-initial",
                            ComposerField { label: "Starts In".to_string(),
                                select {
                                    class: "w-full px-3.5 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    value: "{start_offset_mins.read()}",
                                    onchange: move |e| {
                                        if let Ok(m) = e.value().parse::<u64>() {
                                            start_offset_mins.set(m);
                                        }
                                    },
                                    option { value: "15", "15 minutes" }
                                    option { value: "30", "30 minutes" }
                                    option { value: "60", "1 hour" }
                                    option { value: "180", "3 hours" }
                                    option { value: "1440", "24 hours" }
                                }
                            }
                        }
                    }
                }

                ComposerField { label: "Title".to_string(), required: true,
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "What are you streaming today?",
                        value: "{title.read()}",
                        oninput: move |e| title.set(e.value()),
                    }
                }

                ComposerField { label: "Description".to_string(),
                    textarea {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 min-h-[100px] resize-y",
                        placeholder: "Topics, guests, links, schedule...",
                        value: "{summary.read()}",
                        oninput: move |e| summary.set(e.value()),
                    }
                }

                ComposerField {
                    label: if *status.read() == "live" {
                        "Playback Stream URL (HLS .m3u8)".to_string()
                    } else {
                        "Playback Stream URL (optional until live)".to_string()
                    },
                    required: *status.read() == "live",
                    helper: Some(
                        "HTTPS HLS (.m3u8) or direct video playback URL from your streaming server (OBS + Owncast, MediaMTX, Livepeer, etc.).".to_string(),
                    ),
                    input {
                        r#type: "url",
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "https://your-ingest.example.com/live/stream.m3u8",
                        value: "{stream_url.read()}",
                        oninput: move |e| stream_url.set(e.value()),
                    }
                }
            }

            ComposerCard {
                title: Some("Thumbnail & Discovery".to_string()),

                ComposerField { label: "Cover Thumbnail".to_string(),
                    div { class: "space-y-2.5",
                        input {
                            r#type: "url",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "https://... or upload via Blossom below",
                            value: "{image_url.read()}",
                            oninput: move |e| image_url.set(e.value()),
                        }
                        MediaUploader {
                            button_label: "Upload Thumbnail to Blossom".to_string(),
                            accept: "image/*",
                            on_upload: move |url: String| image_url.set(url),
                        }
                        if is_valid_http_url(image_url.read().trim()) {
                            div { class: "mt-2",
                                img {
                                    src: "{image_url.read()}",
                                    class: "w-full max-w-md aspect-video object-cover rounded-xl border border-border",
                                    alt: "Thumbnail preview",
                                }
                            }
                        }
                    }
                }

                ComposerField { label: "Tags".to_string(),
                    ComposerTagChips {
                        tags: hashtags,
                        placeholder: "bitcoin, music, gaming, irl…".to_string(),
                        suggestions: vec![
                            "live".to_string(),
                            "bitcoin".to_string(),
                            "nostr".to_string(),
                            "music".to_string(),
                            "gaming".to_string(),
                        ],
                    }
                }

                label { class: "flex items-center gap-2.5 pt-1 cursor-pointer select-none",
                    input {
                        r#type: "checkbox",
                        class: "rounded border-border accent-blue-500",
                        checked: *announce_to_feed.read(),
                        onchange: move |e| announce_to_feed.set(e.checked()),
                    }
                    span { class: "text-sm text-foreground",
                        "Also publish a kind-1 announcement note to my followers"
                    }
                }
            }

            // Advanced NIP-53 Options (Relays, Goal, Live Shop, Content Warning, Recording)
            div { class: "rounded-2xl bg-card border border-border overflow-hidden",
                button {
                    r#type: "button",
                    class: "w-full px-5 py-3.5 flex items-center justify-between text-sm font-semibold hover:bg-accent/50 transition cursor-pointer",
                    onclick: move |_| show_advanced.toggle(),
                    span { "Advanced Options (Relays, Zap Goal, Live Shop, Content Warning)" }
                    if *show_advanced.read() {
                        ChevronUpIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    } else {
                        ChevronDownIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    }
                }
                if *show_advanced.read() {
                    div { class: "px-5 pb-5 pt-3 space-y-4 border-t border-border",
                        ComposerField { label: "Stream Chat Relays (comma-separated wss://)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-xl font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "Defaults to your NIP-65 write relays",
                                value: "{custom_relays.read()}",
                                oninput: move |e| custom_relays.set(e.value()),
                            }
                        }
                        ComposerField { label: "NIP-75 Zap Goal Event ID (hex, optional)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-xl font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "64-char hex event ID of a kind-9041 zap goal",
                                value: "{goal_event_id.read()}",
                                oninput: move |e| goal_event_id.set(e.value()),
                            }
                        }
                        ComposerField { label: "Pinned Live Shop Product (optional NIP-99 coordinate)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-xl font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "30402:<pubkey>:<product-d-tag>",
                                value: "{product_coord.read()}",
                                oninput: move |e| product_coord.set(e.value()),
                            }
                        }
                        ComposerField { label: "Recording / Replay URL (optional)".to_string(),
                            input {
                                r#type: "url",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-xl font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "https://example.com/replay.mp4",
                                value: "{recording_url.read()}",
                                oninput: move |e| recording_url.set(e.value()),
                            }
                        }
                        ComposerField { label: "NIP-36 Content Warning (optional)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "Leave blank for general audience",
                                value: "{content_warning.read()}",
                                oninput: move |e| content_warning.set(e.value()),
                            }
                        }
                    }
                }
            }
        }
    }
}

struct PublishStreamRequest {
    title: String,
    summary: String,
    image_url: String,
    stream_url: String,
    recording_url: String,
    hashtags: Vec<String>,
    status: String,
    start_offset_mins: u64,
    custom_relays: String,
    content_warning: String,
    goal_event_id: String,
    product_coord: String,
    announce_to_feed: bool,
}

async fn publish_live_stream(req: PublishStreamRequest) -> Result<String, String> {
    let _client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let pubkey = nostr_client::get_cached_pubkey()?;
    let pubkey_hex = pubkey.to_hex();

    let now_ms = crate::platform::timestamp::now_millis();
    let now_secs = crate::platform::timestamp::now_secs();
    let random_component = uuid::Uuid::new_v4()
        .to_string()
        .split('-')
        .next()
        .unwrap_or("")
        .to_string();
    let d_tag = format!("stream-{now_ms}-{random_component}");

    let starts_ts = if req.status == "planned" && req.start_offset_mins > 0 {
        now_secs.saturating_add(req.start_offset_mins.saturating_mul(60))
    } else {
        now_secs
    };

    let mut relay_list: Vec<String> = req
        .custom_relays
        .split(',')
        .map(|s| s.trim())
        .filter(|s| nostr::types::url::RelayUrl::parse(s).is_ok())
        .map(str::to_string)
        .collect();
    if relay_list.is_empty() {
        relay_list = crate::stores::relay::get_write_relays()
            .into_iter()
            .take(4)
            .collect();
    }

    let mut builder = EventBuilder::new(Kind::LiveEvent, "")
        .tag(Tag::identifier(d_tag.clone()))
        .tag(Tag::custom("title", [req.title.clone()]))
        .tag(Tag::custom("status", [req.status.clone()]))
        .tag(Tag::custom("starts", [starts_ts.to_string()]))
        .tag(Tag::custom("p", vec![pubkey_hex.clone(), String::new(), "Host".to_string()]))
        .tag(Tag::custom("alt", [format!("Live stream: {}", req.title)]));

    if !req.summary.is_empty() {
        builder = builder.tag(Tag::custom("summary", [req.summary.clone()]));
    }
    if is_valid_http_url(&req.image_url) {
        builder = builder.tag(Tag::custom("image", [req.image_url.clone()]));
    }
    if is_valid_http_url(&req.stream_url) {
        builder = builder.tag(Tag::custom("streaming", [req.stream_url.clone()]));
    }
    if is_valid_http_url(&req.recording_url) {
        builder = builder.tag(Tag::custom("recording", [req.recording_url.clone()]));
    }
    if !relay_list.is_empty() {
        builder = builder.tag(Tag::custom(
            "relays",
            relay_list.iter().map(String::as_str),
        ));
    }
    if !req.content_warning.is_empty() {
        builder = builder.tag(Tag::custom("content-warning", [req.content_warning.clone()]));
    }
    if !req.goal_event_id.is_empty()
        && let Ok(eid) = EventId::from_hex(&req.goal_event_id)
    {
        builder = builder.tag(Tag::custom("goal", [eid.to_hex()]));
    }
    if req.product_coord.starts_with("30402:") {
        builder = builder.tag(Tag::custom("a", [req.product_coord.clone()]));
    }

    // Lowercase & deduplicate hashtags per NIP-53
    let mut seen_tags = std::collections::HashSet::new();
    for raw_tag in &req.hashtags {
        let normalized = raw_tag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !normalized.is_empty() && seen_tags.insert(normalized.clone()) {
            builder = builder.tag(Tag::custom("t", [normalized]));
        }
    }

    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {e}"))?;
    live_store::record_observed_live_streams(std::slice::from_ref(&event));
    let write_relays = crate::stores::relay::get_write_relays();
    let fanout_relays = build_stream_fanout_relays(&relay_list, &write_relays);
    let (target_relays, metadata) = if fanout_relays.is_empty() {
        (None, std::collections::HashMap::new())
    } else {
        let mut meta = std::collections::HashMap::new();
        meta.insert(
            crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
            "1".to_string(),
        );
        (Some(fanout_relays), meta)
    };
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("livestream".to_string()),
        target_relays,
        metadata,
    )
    .await?;

    let naddr = build_stream_naddr(&pubkey_hex, &d_tag, &relay_list);

    if req.announce_to_feed {
        let note_content = if req.status == "live" {
            format!("🔴 Going live now: {}\n\nnostr:{}", req.title, naddr)
        } else {
            format!("📅 Upcoming live stream: {}\n\nnostr:{}", req.title, naddr)
        };
        let note_builder = EventBuilder::new(Kind::TextNote, note_content);
        let _ = crate::stores::publish_queue::enqueue_builder(
            note_builder,
            crate::stores::publish_queue::types::QueueEventType::Note,
        )
        .await;
    }

    Ok(naddr)
}

/// Merge the stream's declared `relays` tag with the user's NIP-65 write relays
/// (trimmed, validated, case-insensitively deduplicated) so published kind-30311
/// events reach both declared stream relays and the author's outbox.
fn build_stream_fanout_relays(declared: &[String], write_relays: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for raw in declared.iter().chain(write_relays.iter()) {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() || nostr::types::url::RelayUrl::parse(trimmed).is_err() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            merged.push(trimmed.to_string());
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_stream_fanout_relays_merges_and_deduplicates_declared_and_write_relays() {
        let declared = vec![
            "wss://stream.example.com/".to_string(),
            "not-a-relay".to_string(),
            "wss://shared.example.com".to_string(),
        ];
        let write_relays = vec![
            "wss://SHARED.example.com/".to_string(),
            "wss://outbox.example.com".to_string(),
        ];
        let merged = build_stream_fanout_relays(&declared, &write_relays);
        assert_eq!(
            merged,
            vec![
                "wss://stream.example.com".to_string(),
                "wss://shared.example.com".to_string(),
                "wss://outbox.example.com".to_string(),
            ]
        );
    }
}
