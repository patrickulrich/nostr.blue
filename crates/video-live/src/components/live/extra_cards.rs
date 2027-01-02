//! Additional NIP-53 live-stream card & embed renderers:
//! - `LiveStreamCoordRenderer`: coalesced O(1) `naddr` loader for `zap.stream` / `shosho.live` / `nostr.blue` links
//! - `LiveStreamBubble`: compact live pill for the Home "Live Now" rail & Profile live banners
//! - `LiveChatContextCard`: NoteCard renderer for kind-1311 live chat messages with parent stream header
//! - `LiveRaidCard`: NoteCard & chat renderer for kind-1312 live stream raids
//! - `LiveClipCard`: NoteCard, chat & viewer renderer for kind-1313 live stream clips

use crate::components::icons::{PlaySolidIcon, VideoCameraAlt2Icon};
#[cfg(feature = "nests")]
use crate::components::icons::WavesIcon;
use crate::components::live::stream_card::LiveStreamCard;
use crate::components::{RichContent, StreamStatus, UserAvatar};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles;
use crate::stores::subscription_coordinator;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr::nips::nip19::{FromBech32, Nip19, Nip19Coordinate};
use nostr_sdk::prelude::{Coordinate, Event, Kind, ToBech32};
use nostrblue_protocol::nips::nip53::{
    build_stream_naddr, parse_live_clip, parse_live_raid, parse_live_stream,
};

fn parse_stream_coord_input(input: &str) -> Option<(CoordinateKey, Vec<String>, String)> {
    let trimmed = input.trim();
    let stripped = trimmed.strip_prefix("nostr:").unwrap_or(trimmed);
    if let Ok(Nip19::Coordinate(coord)) = Nip19::from_bech32(stripped) {
        let hints: Vec<String> = coord.relays.iter().map(|r| r.to_string()).collect();
        let key = CoordinateKey::new(
            coord.kind.as_u16(),
            coord.public_key,
            coord.identifier.clone(),
        );
        return Some((key, hints, stripped.to_string()));
    }
    if let Ok(coord) = Coordinate::parse(stripped) {
        let key = CoordinateKey::new(
            coord.kind.as_u16(),
            coord.public_key,
            coord.identifier.clone(),
        );
        let naddr = coord.to_bech32().unwrap_or_else(|_| stripped.to_string());
        return Some((key, Vec::new(), naddr));
    }
    None
}

/// Coalesced O(1) coordinate resolver for kind-30311 livestream embeds (`zap.stream`,
/// `shosho.live`, `nostr.blue/videos/live/...`).
///
/// Uses `event_cache::ADDRESSABLES` + `acquire_coord_ref`, gates on `CLIENT_INITIALIZED`,
/// guards against stale responses on prop changes, and falls back to
/// `fetch_event_by_coordinate_with_relays` (which includes Phase 1.5 Livelier specialty lookup).
#[component]
pub fn LiveStreamCoordRenderer(address: String) -> Element {
    let parsed = parse_stream_coord_input(&address);
    let coord_key = parsed.as_ref().map(|(k, _, _)| k.clone());
    let cached_entity = coord_key.as_ref().and_then(event_cache::get_addressable);

    let mut fallback_event = use_signal(|| None::<Event>);
    let mut loading = use_signal(|| cached_entity.is_none() && coord_key.is_some());
    let mut error = use_signal(|| None::<String>);
    let mut acquired: Signal<Option<CoordinateKey>> = use_signal(|| None);
    let guard = use_stale_guard();

    use_drop(move || {
        if let Some(prev) = acquired.try_write().ok().and_then(|mut w| w.take()) {
            subscription_coordinator::release_coord_ref(&prev);
        }
    });

    let client_ready = *CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&address, &client_ready),
        move |(addr, ready)| {
            let stamp = guard.bump();
            let parsed = parse_stream_coord_input(&addr);
            let next_key = parsed.as_ref().map(|(k, _, _)| k.clone());
            let hints = parsed.as_ref().map(|(_, h, _)| h.clone()).unwrap_or_default();

            fallback_event.set(None);
            error.set(None);

            let prev = acquired.peek().clone();
            if prev != next_key {
                if let Some(old) = prev {
                    subscription_coordinator::release_coord_ref(&old);
                }
                if let Some(ref key) = next_key {
                    subscription_coordinator::acquire_coord_ref(key.clone(), hints.clone());
                }
                acquired.set(next_key.clone());
            }

            let Some(key) = next_key else {
                loading.set(false);
                error.set(Some("Invalid livestream address".to_string()));
                return;
            };

            if event_cache::peek_addressable(&key).is_some() {
                loading.set(false);
                return;
            }
            if !ready {
                loading.set(true);
                return;
            }

            loading.set(true);
            spawn(async move {
                // Give the shared coord_ref coalescer a brief head start, then fall back
                // to full coordinate resolution (including Phase 1.5 Livelier lookup).
                crate::platform::timer::sleep_ms(450).await;
                if guard.is_stale(stamp) {
                    return;
                }
                if event_cache::peek_addressable(&key).is_some() {
                    loading.set(false);
                    return;
                }
                match nostr_client::fetch_event_by_coordinate_with_relays(
                    key.kind,
                    key.pubkey.to_hex(),
                    key.identifier.clone(),
                    hints,
                )
                .await
                {
                    Ok(Some(ev)) => {
                        if !guard.is_stale(stamp) {
                            event_cache::ingest_event(&ev);
                            fallback_event.set(Some(ev));
                            loading.set(false);
                        }
                    }
                    Ok(None) => {
                        if !guard.is_stale(stamp) {
                            error.set(Some("Live stream not found".to_string()));
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if !guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    let resolved = cached_entity
        .as_ref()
        .map(|e| (*e.event).clone())
        .or_else(|| fallback_event.read().clone());

    rsx! {
        div {
            class: "my-2",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            if let Some(ev) = resolved {
                LiveStreamCard { event: ev }
            } else if *loading.read() {
                div { class: "flex items-center gap-3 p-4 bg-card border border-border rounded-xl animate-pulse",
                    div { class: "w-10 h-10 bg-muted rounded-full shrink-0" }
                    div { class: "flex-1 space-y-2",
                        div { class: "h-4 bg-muted rounded w-1/2" }
                        div { class: "h-3 bg-muted rounded w-1/3" }
                    }
                }
            } else if let Some(err) = error.read().as_ref() {
                div { class: "p-3 bg-muted/60 border border-border rounded-xl text-xs text-muted-foreground flex items-center justify-between gap-2",
                    span { "{err}" }
                    if let Some((_, _, ref naddr)) = parsed {
                        Link {
                            to: crate::route_paths::address(&(naddr.clone())),
                            class: "text-primary font-medium hover:underline shrink-0",
                            "Open link →"
                        }
                    }
                }
            }
        }
    }
}

/// Compact pill for the Home "Live Now" rail or compact horizontal lists.
#[component]
pub fn LiveStreamBubble(event: Event) -> Element {
    let d_tag = crate::utils::event::tag_value(&event, "d").unwrap_or_default();
    let coord_key = CoordinateKey::new(Kind::LiveEvent.as_u16(), event.pubkey, d_tag);
    let active_event = event_cache::get_addressable(&coord_key)
        .filter(|cached| cached.event.created_at >= event.created_at)
        .map(|cached| (*cached.event).clone())
        .unwrap_or(event);

    let meta_opt = parse_live_stream(&active_event);
    let host_pk = meta_opt
        .as_ref()
        .map(|m| m.primary_author_pubkey().to_string())
        .unwrap_or_default();
    let author_meta = use_author_metadata(host_pk.clone());
    let Some(meta) = meta_opt else {
        return rsx! {};
    };
    let host_name = author_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&host_pk));
    let host_pic = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    let naddr = meta.naddr();
    let label = meta
        .title
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| host_name.clone());

    rsx! {
        Link {
            to: crate::route_paths::address(&(naddr)),
            class: "shrink-0 inline-flex items-center gap-2 pl-1.5 pr-3 py-1 rounded-full bg-card hover:bg-accent border border-red-500/40 transition shadow-2xs max-w-[240px]",
            div { class: "relative shrink-0",
                div { class: "p-0.5 rounded-full ring-2 ring-red-500",
                    UserAvatar {
                        picture: host_pic,
                        name: host_name.clone(),
                        class: "w-7 h-7 rounded-full".to_string(),
                    }
                }
                span { class: "absolute -bottom-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-red-600 ring-2 ring-background animate-pulse" }
            }
            div { class: "min-w-0 flex-1",
                div { class: "text-xs font-semibold truncate", "{label}" }
                div { class: "text-[11px] text-muted-foreground truncate flex items-center gap-1",
                    span { class: "truncate", "{host_name}" }
                    if let Some(viewers) = meta.current_participants {
                        span { class: "shrink-0 text-red-500 font-medium", "· {viewers}" }
                    }
                }
            }
        }
    }
}

/// NoteCard renderer for Kind 1311 live chat messages when displayed in feeds/profiles/quotes:
/// resolves the parent stream via `acquire_coord_ref` and displays a compact clickable banner
/// above the chat message body.
#[component]
pub fn LiveChatContextCard(event: Event) -> Element {
    let stream_coord = event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("a") {
            let val = slice.get(1)?.trim();
            if val.starts_with("30311:") || val.starts_with("30312:") {
                let hint = slice
                    .get(2)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                return Some((val.to_string(), hint));
            }
        }
        None
    });

    let parsed_coord = stream_coord.as_ref().and_then(|(coord_str, hint)| {
        let c = Coordinate::parse(coord_str).ok()?;
        let key = CoordinateKey::new(c.kind.as_u16(), c.public_key, c.identifier.clone());
        let naddr = if let Some(h) = hint
            && let Ok(relay_url) = nostr::types::url::RelayUrl::parse(h)
        {
            Nip19Coordinate::new(c.clone(), vec![relay_url])
                .to_bech32()
                .unwrap_or_else(|_| c.to_bech32().unwrap_or_else(|_| coord_str.clone()))
        } else {
            c.to_bech32().unwrap_or_else(|_| coord_str.clone())
        };
        Some((key, hint.clone().into_iter().collect::<Vec<_>>(), naddr))
    });

    let coord_key = parsed_coord.as_ref().map(|(k, _, _)| k.clone());
    let cached_stream = coord_key.as_ref().and_then(event_cache::get_addressable);
    let mut acquired: Signal<Option<CoordinateKey>> = use_signal(|| None);

    use_drop(move || {
        if let Some(prev) = acquired.try_write().ok().and_then(|mut w| w.take()) {
            subscription_coordinator::release_coord_ref(&prev);
        }
    });

    let coord_key_for_eff = coord_key.clone();
    let hints_for_eff = parsed_coord
        .as_ref()
        .map(|(_, h, _)| h.clone())
        .unwrap_or_default();
    use_effect(use_reactive(&coord_key_for_eff, move |next_key| {
        let prev = acquired.peek().clone();
        if prev != next_key {
            if let Some(old) = prev {
                subscription_coordinator::release_coord_ref(&old);
            }
            if let Some(ref key) = next_key {
                subscription_coordinator::acquire_coord_ref(key.clone(), hints_for_eff.clone());
            }
            acquired.set(next_key);
        }
    }));

    let stream_meta = cached_stream
        .as_ref()
        .and_then(|e| parse_live_stream(&e.event));
    let now_secs = crate::platform::timestamp::now_secs();
    let status = stream_meta
        .as_ref()
        .map(|m| StreamStatus::from(m.effective_status(now_secs)));

    rsx! {
        div { class: "space-y-2",
            if let Some((_, _, ref naddr)) = parsed_coord {
                Link {
                    to: crate::route_paths::address(&(naddr.clone())),
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    class: "flex items-center gap-2.5 px-3 py-2 rounded-lg bg-muted/60 hover:bg-accent border border-border/70 transition text-xs",
                    VideoCameraAlt2Icon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    div { class: "min-w-0 flex-1",
                        span { class: "text-muted-foreground mr-1", "Live chat in" }
                        span { class: "font-semibold text-foreground truncate",
                            {
                                stream_meta
                                    .as_ref()
                                    .and_then(|m| m.title.as_deref())
                                    .unwrap_or("Live Stream")
                            }
                        }
                    }
                    if status == Some(StreamStatus::Live) {
                        span { class: "px-1.5 py-0.5 rounded bg-red-600 text-white text-[10px] font-bold shrink-0",
                            "LIVE"
                        }
                    }
                }
            }
            RichContent {
                content: event.content.clone(),
                tags: event.tags.iter().cloned().collect(),
                author_pubkey: Some(event.pubkey.to_hex()),
                ancestor_event_ids: vec![event.id.to_hex()],
            }
        }
    }
}

/// Renderer for Kind 1312 live stream raid events (usable in both NoteCard and LiveChat).
#[component]
pub fn LiveRaidCard(event: Event, #[props(default = false)] compact: bool) -> Element {
    let raid_opt = parse_live_raid(&event);
    let target_pk = raid_opt
        .as_ref()
        .and_then(|raid| raid.to_coordinate.as_deref())
        .and_then(|s| Coordinate::parse(s).ok())
        .map(|c| c.public_key.to_hex());
    let target_meta = use_author_metadata(target_pk.clone().unwrap_or_default());
    let Some(raid) = raid_opt else {
        return rsx! {};
    };
    let target_naddr = raid.to_coordinate.as_deref().and_then(|coord_str| {
        let c = Coordinate::parse(coord_str).ok()?;
        let relays = raid.to_relay_hint.clone().into_iter().collect::<Vec<_>>();
        Some(build_stream_naddr(
            &c.public_key.to_hex(),
            &c.identifier,
            &relays,
        ))
    });
    let target_name = target_pk.as_ref().map(|pk| {
        target_meta
            .read()
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(pk))
    });

    rsx! {
        div {
            class: if compact {
                "rounded-xl bg-purple-500/10 border border-purple-500/30 px-3 py-2 text-xs space-y-1.5"
            } else {
                "rounded-xl bg-purple-500/10 border border-purple-500/30 p-3.5 text-sm space-y-2"
            },
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "flex items-center justify-between gap-2",
                div { class: "font-semibold text-purple-600 dark:text-purple-300 flex items-center gap-1.5",
                    span { "🚀" }
                    if let Some(ref name) = target_name {
                        "Live Raid to {name}"
                    } else {
                        "Live Raid"
                    }
                }
                if let Some(ref naddr) = target_naddr {
                    Link {
                        to: crate::route_paths::address(&(naddr.clone())),
                        class: "px-2.5 py-1 rounded-full bg-purple-600 hover:bg-purple-700 text-white text-xs font-semibold transition shrink-0",
                        "Join Raid →"
                    }
                }
            }
            if !raid.message.trim().is_empty() {
                p { class: "text-foreground/90 whitespace-pre-wrap", "{raid.message}" }
            }
        }
    }
}

/// Renderer for Kind 1313 live stream clip events (usable in NoteCard, LiveChat, and Viewer Clips rail).
#[component]
pub fn LiveClipCard(event: Event, #[props(default = false)] compact: bool) -> Element {
    let mut playing = use_signal(|| false);
    let clip_opt = parse_live_clip(&event);
    let host_pk = clip_opt
        .as_ref()
        .map(|clip| {
            clip.host_pubkey
                .clone()
                .or_else(|| {
                    clip.stream_coordinate
                        .as_deref()
                        .and_then(|s| Coordinate::parse(s).ok())
                        .map(|c| c.public_key.to_hex())
                })
                .unwrap_or_else(|| clip.author_pubkey.clone())
        })
        .unwrap_or_default();
    let host_meta = use_author_metadata(host_pk.clone());
    let Some(clip) = clip_opt else {
        return rsx! {};
    };

    let stream_naddr = clip.stream_coordinate.as_deref().and_then(|coord_str| {
        let c = Coordinate::parse(coord_str).ok()?;
        let relays = clip.stream_relay_hint.clone().into_iter().collect::<Vec<_>>();
        Some(build_stream_naddr(
            &c.public_key.to_hex(),
            &c.identifier,
            &relays,
        ))
    });

    let valid_clip_url = clip
        .clip_url
        .as_deref()
        .filter(|u| is_valid_http_url(u))
        .map(str::to_string);

    let host_name = host_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&host_pk));

    rsx! {
        div {
            class: if compact {
                "rounded-xl bg-blue-500/10 border border-blue-500/30 p-2.5 text-xs space-y-2"
            } else {
                "rounded-xl bg-card border border-border overflow-hidden text-sm space-y-2.5 p-3.5"
            },
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "flex items-center justify-between gap-2",
                div { class: "min-w-0",
                    div { class: "font-semibold flex items-center gap-1.5 truncate",
                        span { "🎬" }
                        span { class: "truncate", "{clip.title.as_deref().unwrap_or(\"Live Stream Clip\")}" }
                    }
                    div { class: "text-[11px] text-muted-foreground truncate",
                        "Clipped from {host_name}"
                    }
                }
                if let Some(ref naddr) = stream_naddr {
                    Link {
                        to: crate::route_paths::address(&(naddr.clone())),
                        class: "text-xs font-medium text-primary hover:underline shrink-0",
                        "Stream →"
                    }
                }
            }
            if let Some(ref url) = valid_clip_url {
                if *playing.read() {
                    video {
                        src: "{url}",
                        class: "w-full aspect-video rounded-lg bg-black",
                        controls: true,
                        autoplay: true,
                        playsinline: true,
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "w-full py-3 rounded-lg bg-muted hover:bg-accent border border-border flex items-center justify-center gap-2 font-medium transition cursor-pointer",
                        onclick: move |_| playing.set(true),
                        PlaySolidIcon { class: "w-4 h-4 text-primary".to_string() }
                        "Play Clip"
                    }
                }
            }
            if !clip.content.trim().is_empty() {
                p { class: "text-muted-foreground whitespace-pre-wrap", "{clip.content}" }
            }
        }
    }
}

/// Compact live audio Nest pill for the Home "Live Now" rail.
#[cfg(feature = "nests")]
#[component]
fn NestLiveBubble(item: crate::stores::live_store::FollowingLiveNest) -> Element {
    let host_pk = item.space.pubkey.clone();
    let author_meta = use_author_metadata(host_pk.clone());
    let host_name = author_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&host_pk));
    let host_pic = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    let naddr = item.space.naddr.clone();
    let label = if item.space.room_name.trim().is_empty() {
        host_name.clone()
    } else {
        item.space.room_name.clone()
    };

    rsx! {
        Link {
            to: crate::route_paths::address(&(naddr)),
            class: "shrink-0 inline-flex items-center gap-2 pl-1.5 pr-3 py-1 rounded-full bg-card hover:bg-accent border border-violet-500/40 transition shadow-2xs max-w-[240px]",
            div { class: "relative shrink-0",
                div { class: "p-0.5 rounded-full ring-2 ring-violet-500",
                    UserAvatar {
                        picture: host_pic,
                        name: host_name.clone(),
                        class: "w-7 h-7 rounded-full".to_string(),
                    }
                }
                span { class: "absolute -bottom-0.5 -right-0.5 w-3.5 h-3.5 rounded-full bg-violet-600 text-white ring-2 ring-background flex items-center justify-center",
                    WavesIcon { class: "w-2 h-2".to_string() }
                }
            }
            div { class: "min-w-0 flex-1",
                div { class: "text-xs font-semibold truncate", "{label}" }
                div { class: "text-[11px] text-muted-foreground truncate flex items-center gap-1",
                    span { class: "truncate", "{host_name}" }
                    if let Some(listeners) = item.participant_count {
                        span { class: "shrink-0 text-violet-500 font-medium", "· {listeners}" }
                    } else {
                        span { class: "shrink-0 text-violet-500 font-medium", "· Audio" }
                    }
                }
            }
        }
    }
}

/// Isolated "Live Now" horizontal bubble rail for the Home feed.
///
/// Loads followed kind-30311 streams and kind-30312 audio Nests once after signer &
/// NIP-65 relays are ready, and renders nothing when no followed creators are live.
#[component]
pub fn HomeLiveNowRail() -> Element {
    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let is_auth = crate::stores::auth_store::AUTH_STATE.read().is_authenticated;
    let already_loaded = *crate::stores::live_store::FOLLOWING_LIVE_LOADED.read();
    let nests_loaded = *crate::stores::live_store::FOLLOWING_LIVE_NESTS_LOADED.read();

    use_effect(use_reactive(
        (&client_ready, &has_signer, &relays_ready, &is_auth, &already_loaded),
        move |(c_ready, signer, r_ready, auth, loaded)| {
            if !c_ready || !auth || loaded || (signer && !r_ready) {
                return;
            }
            spawn(async move {
                let _ = crate::routes::video::live_discovery::load_live_directory_page(
                    None,
                    crate::routes::video::live_discovery::LiveStreamStatusFilter::Live,
                )
                .await;
            });
        },
    ));

    #[cfg(feature = "nests")]
    use_effect(use_reactive(
        (&client_ready, &has_signer, &relays_ready, &is_auth, &nests_loaded),
        move |(c_ready, signer, r_ready, auth, loaded)| {
            if !c_ready || !auth || loaded || (signer && !r_ready) {
                return;
            }
            spawn(async move {
                crate::stores::live_store::load_following_live_nests().await;
            });
        },
    ));
    #[cfg(not(feature = "nests"))]
    let _ = nests_loaded;

    let live_streams = crate::stores::live_store::FOLLOWING_LIVE_STREAMS.read();
    let now_secs = crate::platform::timestamp::now_secs();
    let active: Vec<Event> = live_streams
        .iter()
        .filter(|ev| {
            parse_live_stream(ev).is_some_and(|m| {
                m.effective_status(now_secs)
                    == nostrblue_protocol::nips::nip53::LiveStatus::Live
                    && m.streaming_url.is_some()
            })
        })
        .take(10)
        .cloned()
        .collect();

    #[cfg(feature = "nests")]
    let active_nests: Vec<crate::stores::live_store::FollowingLiveNest> =
        crate::stores::live_store::FOLLOWING_LIVE_NESTS
            .read()
            .iter()
            .take(10)
            .cloned()
            .collect();
    #[cfg(not(feature = "nests"))]
    let active_nests: Vec<crate::stores::live_store::FollowingLiveNest> = Vec::new();

    if active.is_empty() && active_nests.is_empty() {
        return rsx! {};
    }

    let has_streams = !active.is_empty();
    #[cfg(feature = "nests")]
    let has_nests = !active_nests.is_empty();

    #[cfg(feature = "nests")]
    let nests_link: Element = if has_nests {
        rsx! {
            Link {
                to: crate::route_paths::nests_home(),
                class: "text-xs font-medium text-violet-500 hover:underline",
                "Nests →"
            }
        }
    } else {
        rsx! {}
    };
    #[cfg(not(feature = "nests"))]
    let nests_link: Element = rsx! {};

    #[cfg(feature = "nests")]
    let nest_bubbles: Element = rsx! {
        for item in active_nests.iter() {
            NestLiveBubble { key: "nest-{item.space.coordinate}", item: item.clone() }
        }
    };
    #[cfg(not(feature = "nests"))]
    let nest_bubbles: Element = rsx! {};

    rsx! {
        div { class: "border-b border-border px-4 py-2.5 bg-background/80",
            div { class: "flex items-center justify-between mb-2",
                div { class: "flex items-center gap-1.5 text-xs font-bold uppercase tracking-wide text-red-500",
                    span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse" }
                    "Live Now"
                }
                div { class: "flex items-center gap-3",
                    {nests_link}
                    if has_streams {
                        Link {
                            to: crate::route_paths::videos_live(),
                            class: "text-xs font-medium text-primary hover:underline",
                            "See all →"
                        }
                    }
                }
            }
            div { class: "flex items-center gap-2 overflow-x-auto scrollbar-hide pb-0.5",
                for ev in active.iter() {
                    LiveStreamBubble { key: "stream-{ev.id}", event: ev.clone() }
                }
                {nest_bubbles}
            }
        }
    }
}
