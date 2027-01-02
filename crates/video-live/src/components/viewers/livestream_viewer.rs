//! Full NIP-53 Live Stream Viewer (`/naddr1...` for Kind 30311).
//!
//! - Instant paint from `event_cache::ADDRESSABLES` + readiness-gated fetch + live Kind-30311
//!   update subscription (pool + stream relays + persistent Livelier bridge relay).
//! - Automatic VOD replay playback (`recording` URL on ended streams), multi-URL failover,
//!   Theater Mode, collapsible chat, and pop-out persistent Mini-Player.
//! - Verified Top Zappers leaderboard, NIP-75 Zap Goal header, ZapRaiser bar, Raid banner,
//!   Clips tab, optional NIP-99 Live Shop tab, and inline Host Studio controls (live edit,
//!   status/recording transition, pin message, raid another stream, announce to feed).

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    ArrowLeftIcon, CalendarIcon, CheckCircleSolidIcon, FilmIcon, FlameIcon, MiniStreamCardIcon,
    RadioIcon, RefreshIcon, SendIcon, ShareIcon, SparklesIcon, WarningTriangleAltIcon, ZapIcon,
};
#[cfg(feature = "marketplace")]
use crate::components::icons::ShoppingBagIcon;
use crate::components::live::chat::LiveZapContribution;
use crate::components::live::stream_card::{format_stream_duration, format_stream_subtitle};
use crate::components::live::{LiveClipCard, LiveRaidCard};
#[cfg(feature = "marketplace")]
use crate::components::ShopProductCard;
use crate::components::{
    LiveChat, LiveStreamPlayer, LiveStreamRecipePanel, Modal, SensitiveGuard, ShareModal,
    ShareTarget, StreamStatus, UserAvatar, ZapModal,
};
use nostrblue_ui::{DialogTitle, ModalSize};
use crate::hooks::{
    use_author_metadata, use_follow_action, use_relay_subscription, use_relay_subscription_to,
    use_stale_guard,
};
use crate::lifecycle::engagement_port;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::live_store::{self, LiveMiniPlayerStateStoreExt, LIVE_MINI_PLAYER};
use crate::stores::nostr_client::{
    self, fetch_event_by_coordinate_with_relays, CLIENT_INITIALIZED, HAS_SIGNER,
};
use crate::stores::{auth_store, profiles};
use crate::utils::format::format_sats_compact;
use crate::utils::nips::nip19::ParsedNaddr;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Event, EventBuilder, EventId, Filter, Kind, PublicKey, Tag};
use nostrblue_protocol::nips::nip53::{
    parse_live_stream, LiveParticipantRole, ParsedLiveStream, KIND_LIVE_RAID,
};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum ViewerInfoTab {
    #[default]
    About,
    Clips,
    Recipe,
    #[cfg(feature = "marketplace")]
    Shop,
}

#[derive(Clone, Debug, PartialEq)]
struct TopZapperEntry {
    bucket_key: String,
    total_sats: u64,
    is_anonymous: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ResolvedZapGoal {
    event: Event,
    event_id: String,
    title: String,
    target_sats: u64,
    raised_sats: u64,
    recipient_name: String,
    lud16: Option<String>,
    lud06: Option<String>,
    relays: Vec<String>,
}

const ANON_ZAPPER_KEY: &str = "anon";

fn aggregate_top_zappers(
    contributions: &HashMap<String, LiveZapContribution>,
    limit: usize,
) -> Vec<TopZapperEntry> {
    let mut totals: HashMap<String, u64> = HashMap::new();
    for c in contributions.values() {
        let key = c
            .sender_pubkey
            .clone()
            .unwrap_or_else(|| ANON_ZAPPER_KEY.to_string());
        *totals.entry(key).or_insert(0) += c.sats;
    }
    let mut entries: Vec<TopZapperEntry> = totals
        .into_iter()
        .map(|(bucket_key, total_sats)| TopZapperEntry {
            is_anonymous: bucket_key == ANON_ZAPPER_KEY,
            bucket_key,
            total_sats,
        })
        .collect();
    entries.sort_compact_by(|a, b| {
        b.total_sats
            .cmp(&a.total_sats)
            .then_with(|| a.bucket_key.cmp(&b.bucket_key))
    });
    entries.truncate(limit);
    entries
}

#[component]
pub fn LiveStreamViewer(note_id: String) -> Element {
    let navigator = navigator();
    let toast = consume_toast();
    let parsed_naddr = use_memo(use_reactive(&note_id, |id| {
        crate::utils::nips::nip19::parse_naddr(&id).ok()
    }));
    let coord_key_memo = use_memo(move || {
        let p = parsed_naddr.read();
        let parsed = p.as_ref()?;
        let pk = PublicKey::parse(&parsed.pubkey).ok()?;
        Some(CoordinateKey::new(parsed.kind, pk, parsed.identifier.clone()))
    });

    // O(1) instant reactive read from event_cache::ADDRESSABLES
    let cached_entity = coord_key_memo
        .read()
        .as_ref()
        .and_then(event_cache::get_addressable);

    let mut fetched_event = use_signal(|| None::<Event>);
    let mut loading = use_signal(|| cached_entity.is_none());
    let mut error = use_signal(|| None::<String>);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_goal_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_edit_modal = use_signal(|| false);
    let mut show_raid_modal = use_signal(|| false);
    let mut theater_mode = use_signal(|| false);
    let mut chat_visible = use_signal(|| true);
    let mut info_tab = use_signal(|| ViewerInfoTab::About);
    let mut mobile_info_open = use_signal(|| false);

    // Room side-channels fed by LiveChat & goal fetch
    let mut zap_contributions = use_signal(HashMap::<String, LiveZapContribution>::new);
    let mut latest_raid = use_signal(|| None::<Event>);
    let mut stream_clips = use_signal(Vec::<Event>::new);
    let mut resolved_goal = use_signal(|| None::<ResolvedZapGoal>);
    #[cfg(feature = "marketplace")]
    let mut shop_products = use_signal(Vec::<crate::utils::nips::nip99::Product>::new);

    let fetch_guard = use_stale_guard();
    let goal_guard = use_stale_guard();
    #[cfg(feature = "marketplace")]
    let shop_guard = use_stale_guard();

    let has_signer = use_memo(move || *HAS_SIGNER.read());
    let client_ready = *CLIENT_INITIALIZED.read();
    let relays_ready = !*HAS_SIGNER.read() || *crate::stores::relay::USER_RELAYS_APPLIED.read();

    let mut last_loaded_coord = use_signal(|| None::<String>);

    let parsed_naddr_val = parsed_naddr.read().clone();

    // Initial readiness-gated coordinate fetch (includes Phase 1.5 Livelier lookup)
    use_effect(use_reactive(
        (&client_ready, &relays_ready, &parsed_naddr_val),
        move |(c_ready, r_ready, parsed)| {
            if !c_ready || !r_ready {
                return;
            }
            let Some(parsed) = parsed else {
                error.set(Some("Invalid livestream address".to_string()));
                loading.set(false);
                return;
            };
            let stamp = fetch_guard.bump();
            let ParsedNaddr {
                pubkey: author_pk,
                identifier: dtag,
                kind,
                relay_hints,
                ..
            } = parsed;

            let coord_str = format!("{kind}:{author_pk}:{dtag}");
            let switched_stream = last_loaded_coord.peek().as_deref() != Some(coord_str.as_str());
            if switched_stream {
                last_loaded_coord.set(Some(coord_str.clone()));
                fetched_event.set(None);
                zap_contributions.write().clear();
                latest_raid.set(None);
                stream_clips.write().clear();
                resolved_goal.set(None);
                #[cfg(feature = "marketplace")]
                shop_products.write().clear();
            }

            // Close mini-player if user returned to the same stream
            if *LIVE_MINI_PLAYER.resolve().active().peek()
                && *LIVE_MINI_PLAYER.resolve().coordinate().peek() == coord_str
            {
                live_store::close_mini_player();
            }

            let has_cache = coord_key_memo
                .peek()
                .as_ref()
                .and_then(event_cache::peek_addressable)
                .is_some();
            if !has_cache && fetched_event.peek().is_none() {
                loading.set(true);
            }
            error.set(None);

            spawn(async move {
                match fetch_event_by_coordinate_with_relays(
                    kind,
                    author_pk.clone(),
                    dtag,
                    relay_hints,
                )
                .await
                {
                    Ok(Some(event)) => {
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        if let Some(meta) = parse_live_stream(&event) {
                            if let Some(ref url) = meta.streaming_url {
                                live_store::reset_liveness_if_offline(url);
                            }
                            live_store::record_observed_live_streams(std::slice::from_ref(&event));
                            fetched_event.set(Some(event));
                            loading.set(false);
                        } else {
                            error.set(Some("Failed to parse stream metadata".to_string()));
                            loading.set(false);
                        }
                    }
                    Ok(None) => {
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        if !has_cache {
                            error.set(Some("Stream not found".to_string()));
                        }
                        loading.set(false);
                    }
                    Err(e) => {
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        if !has_cache {
                            error.set(Some(format!("Failed to load stream: {e}")));
                        }
                        loading.set(false);
                    }
                }
            });
        },
    ));

    // Resolve active stream event (newest between ADDRESSABLES cache & direct fetch)
    let active_event: Option<Event> = match (
        cached_entity.as_ref().map(|e| (*e.event).clone()),
        fetched_event.read().clone(),
    ) {
        (Some(a), Some(b)) => Some(if a.created_at >= b.created_at { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let active_meta: Option<ParsedLiveStream> = active_event.as_ref().and_then(parse_live_stream);

    // Live Kind-30311 update subscription (connected READ pool + stream relays + Livelier!)
    {
        let update_filter = parsed_naddr.read().as_ref().and_then(|p| {
            let pk = PublicKey::parse(&p.pubkey).ok()?;
            Some(
                Filter::new()
                    .kind(Kind::LiveEvent)
                    .author(pk)
                    .identifier(p.identifier.clone()),
            )
        });
        let mut target_relays: Vec<String> = active_meta
            .as_ref()
            .map(|m| m.relays.clone())
            .unwrap_or_default();
        if crate::stores::relay::e2e_override::active_e2e_relay().is_none()
            && !crate::stores::relay::is_relay_blocked(
                crate::stores::relay::specialty::urls::LIVELIER,
            )
            && !target_relays
                .iter()
                .any(|r| r.eq_ignore_ascii_case(crate::stores::relay::specialty::urls::LIVELIER))
        {
            target_relays.push(crate::stores::relay::specialty::urls::LIVELIER.to_string());
        }

        let live_ready = client_ready && relays_ready;
        let pool_update_filter = if live_ready {
            update_filter.clone()
        } else {
            None
        };
        let targeted_update_filter = if live_ready && !target_relays.is_empty() {
            update_filter
        } else {
            None
        };

        let mut on_stream_update = move |ev: &Event| {
            if ev.kind == Kind::LiveEvent {
                let should_set = fetched_event
                    .peek()
                    .as_ref()
                    .is_none_or(|cur| ev.id != cur.id && ev.created_at >= cur.created_at);
                if should_set {
                    live_store::record_observed_live_streams(std::slice::from_ref(ev));
                    fetched_event.set(Some(ev.clone()));
                }
            }
        };

        use_relay_subscription(pool_update_filter, move |ev| on_stream_update(ev));
        use_relay_subscription_to(targeted_update_filter, None, target_relays, move |ev| {
            on_stream_update(ev);
        });
    }

    // Fetch NIP-75 Zap Goal (kind 9041 + verified #e zaps) when stream carries `goal` tag
    {
        let goal_id_opt = active_meta.as_ref().and_then(|m| m.goal_event_id.clone());
        use_effect(use_reactive(&goal_id_opt, move |goal_id| {
            let stamp = goal_guard.bump();
            let Some(gid) = goal_id else {
                resolved_goal.set(None);
                return;
            };
            let Ok(eid) = EventId::from_hex(&gid) else {
                return;
            };
            spawn(async move {
                let Ok(Some(located)) = nostr_client::fetch_event_by_id(
                    &gid,
                    nostr_client::FetchProfile::Ui,
                )
                .await
                else {
                    return;
                };
                if goal_guard.is_stale(stamp) {
                    return;
                }
                let goal_ev = located.event;
                // NIP-75: strictly verify the referenced event is a Kind 9041 Zap Goal
                // so a malicious stream cannot hijack `goal` to point at an unrelated event.
                if goal_ev.kind != Kind::Custom(9041) {
                    log::warn!(
                        "Ignoring non-9041 event {} (kind {}) referenced by stream goal tag",
                        gid,
                        goal_ev.kind.as_u16()
                    );
                    resolved_goal.set(None);
                    return;
                }
                let target_msats: u64 = goal_ev
                    .tags
                    .iter()
                    .find(|t| t.kind() == "amount")
                    .and_then(|t| t.content())
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                let target_sats = target_msats / 1000;
                if target_sats == 0 {
                    return;
                }
                let title = goal_ev
                    .tags
                    .iter()
                    .find(|t| t.kind() == "summary")
                    .and_then(|t| t.content())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let trimmed = goal_ev.content.trim();
                        if trimmed.is_empty() {
                            "Stream Zap Goal".to_string()
                        } else {
                            trimmed.chars().take(100).collect()
                        }
                    });
                // Extract NIP-75 `relays` tag for goal zap receipt delivery.
                let goal_relays: Vec<String> = goal_ev
                    .tags
                    .iter()
                    .filter(|t| t.kind() == "relays")
                    .flat_map(|t| t.as_slice().iter().skip(1).cloned())
                    .filter(|r| r.starts_with("wss://") || r.starts_with("ws://"))
                    .collect();
                let goal_author_hex = goal_ev.pubkey.to_hex();
                let goal_profile = profiles::fetch_profile(goal_author_hex.clone()).await.ok();
                if goal_guard.is_stale(stamp) {
                    return;
                }
                let recipient_name = goal_profile
                    .as_ref()
                    .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| truncate_pubkey(&goal_author_hex));
                let lud16 = goal_profile.as_ref().and_then(|p| p.lud16.clone());
                let lud06 = goal_profile.as_ref().and_then(|p| p.lud06.clone());

                if let Some(port) = engagement_port() {
                    port.prime_zap_recipient_pubkeys(vec![goal_ev.pubkey]).await;
                }
                let zap_filter = Filter::new()
                    .kind(Kind::ZapReceipt)
                    .event(eid)
                    .limit(200);
                let receipts = nostr_client::fetch(zap_filter, nostr_client::FetchProfile::Ui)
                    .await
                    .unwrap_or_default();
                if goal_guard.is_stale(stamp) {
                    return;
                }
                let mut raised_sats = 0u64;
                if let Some(port) = engagement_port() {
                    for receipt in &receipts {
                        if let Some(zap) = port.verified_zap_to(receipt, &eid, &goal_ev.pubkey) {
                            let sats = zap.amount_sats;
                            raised_sats = raised_sats.saturating_add(sats);
                            zap_contributions.write().entry(receipt.id.to_hex()).or_insert(
                                LiveZapContribution {
                                    receipt_id: receipt.id.to_hex(),
                                    sender_pubkey: zap.sender.map(|s| s.to_hex()),
                                    sats,
                                },
                            );
                        }
                    }
                }
                resolved_goal.set(Some(ResolvedZapGoal {
                    event: goal_ev,
                    event_id: gid,
                    title,
                    target_sats,
                    raised_sats,
                    recipient_name,
                    lud16,
                    lud06,
                    relays: goal_relays,
                }));
            });
        }));
    }

    // Fetch pinned NIP-99 Live Shop products (`30402:<pk>:<d>`) when tagged on stream
    #[cfg(feature = "marketplace")]
    {
        let product_coords = active_meta
            .as_ref()
            .map(|m| m.product_coords.clone())
            .unwrap_or_default();
        use_effect(use_reactive(&product_coords, move |coords| {
            let stamp = shop_guard.bump();
            if coords.is_empty() {
                shop_products.set(Vec::new());
                return;
            }
            spawn(async move {
                let mut loaded = Vec::new();
                for coord_str in coords.iter().take(8) {
                    if let Ok(c) = nostr_sdk::prelude::Coordinate::parse(coord_str)
                        && let Ok(Some(ev)) = fetch_event_by_coordinate_with_relays(
                            c.kind.as_u16(),
                            c.public_key.to_hex(),
                            c.identifier,
                            Vec::new(),
                        )
                        .await
                        && let Ok(prod) = crate::utils::nips::nip99::parse_product(&ev)
                    {
                        loaded.push(prod);
                    }
                }
                if !shop_guard.is_stale(stamp) {
                    shop_products.set(loaded);
                }
            });
        }));
    }

    // O(1) tracked host metadata (fixes untracked profiles::get_profile bug!)
    let host_pubkey_hex = active_meta
        .as_ref()
        .map(|m| m.primary_author_pubkey().to_string())
        .or_else(|| parsed_naddr.read().as_ref().map(|p| p.pubkey.clone()))
        .unwrap_or_default();
    let host_metadata = use_author_metadata(host_pubkey_hex.clone());
    let follow_action = use_follow_action(host_pubkey_hex.clone());

    let host_name = host_metadata
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&host_pubkey_hex));
    let host_picture = host_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    let host_lud16 = host_metadata
        .read()
        .as_ref()
        .and_then(|m| m.lud16.clone())
        .filter(|s| !s.trim().is_empty());
    let host_lud06 = host_metadata
        .read()
        .as_ref()
        .and_then(|m| m.lud06.clone())
        .filter(|s| !s.trim().is_empty());

    let my_pubkey = auth_store::get_pubkey();
    let is_owner_or_host = my_pubkey.as_deref().is_some_and(|me| {
        active_event
            .as_ref()
            .is_some_and(|ev| ev.pubkey.to_hex().eq_ignore_ascii_case(me))
    });

    let handle_refresh = move |_| {
        let parsed = (*parsed_naddr.read()).clone();
        let Some(parsed) = parsed else { return };
        let stamp = fetch_guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            let ParsedNaddr {
                pubkey: author_pk,
                identifier: dtag,
                kind,
                relay_hints,
                ..
            } = parsed;
            match fetch_event_by_coordinate_with_relays(kind, author_pk, dtag, relay_hints).await {
                Ok(Some(event)) => {
                    if !fetch_guard.is_stale(stamp) {
                        live_store::record_observed_live_streams(std::slice::from_ref(&event));
                        fetched_event.set(Some(event));
                        loading.set(false);
                    }
                }
                Ok(None) => {
                    if !fetch_guard.is_stale(stamp) {
                        error.set(Some("Stream not found".to_string()));
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !fetch_guard.is_stale(stamp) {
                        error.set(Some(format!("Failed to refresh: {e}")));
                        loading.set(false);
                    }
                }
            }
        });
    };

    // Pin chat message callback (Host only)
    let active_event_ref =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None::<Event>)));
    *active_event_ref.borrow_mut() = active_event.clone();
    let on_pin_cb = {
        let ev_ref = active_event_ref.clone();
        use_callback(move |msg_id: String| {
            let Some(ev_base) = ev_ref.borrow().clone() else {
                return;
            };
            spawn(async move {
                match republish_stream_with_pinned(&ev_base, Some(&msg_id)).await {
                    Ok(updated) => {
                        live_store::record_observed_live_streams(std::slice::from_ref(&updated));
                        fetched_event.set(Some(updated));
                        toast.info("Pinned message to live chat".to_string(), ToastOptions::new());
                    }
                    Err(e) => {
                        toast.error(format!("Failed to pin message: {e}"), ToastOptions::new());
                    }
                }
            });
        })
    };
    let pin_handler: Option<EventHandler<String>> =
        (is_owner_or_host && active_event.is_some()).then_some(on_pin_cb);
    let on_quick_zap_cb = use_callback(move |_: ()| show_zap_modal.set(true));

    let top_zappers = aggregate_top_zappers(&zap_contributions.read(), 10);
    let total_stream_zaps: u64 = zap_contributions.read().values().map(|c| c.sats).sum();
    let linked_recipe_coord = active_event.as_ref().and_then(|ev| {
        ev.tags.iter().find_map(|tag| {
            let s = tag.as_slice();
            (s.first().map(String::as_str) == Some("a"))
                .then(|| s.get(1).filter(|c| c.starts_with("30023:")).cloned())
                .flatten()
        })
    });
    let now_secs = crate::platform::timestamp::now_secs();
    let is_theater = *theater_mode.read();
    let show_chat = *chat_visible.read();

    let on_toggle_theater_cb = use_callback(move |_: ()| {
        theater_mode.toggle();
    });
    let mut mini_payload = use_signal(|| {
        None::<(
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            bool,
        )>
    });
    let on_minimize_cb = use_callback(move |_: ()| {
        if let Some((
            naddr_m,
            coord_m,
            title_m,
            host_name_m,
            host_pk_m,
            host_pic_m,
            url_m,
            poster_m,
            is_replay_m,
        )) = mini_payload.peek().clone()
        {
            live_store::open_mini_player(
                naddr_m,
                coord_m,
                title_m,
                host_name_m,
                host_pk_m,
                host_pic_m,
                url_m,
                poster_m,
                is_replay_m,
            );
            navigator.push(crate::route_paths::videos_live());
        }
    });
    {
        let next_mini_payload = active_meta.as_ref().and_then(|meta| {
            let eff: StreamStatus = meta.effective_status(now_secs).into();
            let (url_opt, is_replay_mode) = match eff {
                StreamStatus::Live => (
                    live_store::select_playable_streaming_urls(&meta.streaming_urls).0,
                    false,
                ),
                StreamStatus::Ended if meta.has_replay() => (meta.recording_url.clone(), true),
                _ => (None, false),
            };
            let url = url_opt?;
            let cover = meta
                .image
                .as_deref()
                .filter(|u| is_valid_http_url(u))
                .map(str::to_string);
            Some((
                meta.naddr(),
                meta.coordinate.clone(),
                meta.title.clone().unwrap_or_else(|| "Live Stream".to_string()),
                host_name.clone(),
                host_pubkey_hex.clone(),
                host_picture.clone(),
                url,
                cover,
                is_replay_mode,
            ))
        });
        use_effect(use_reactive(&next_mini_payload, move |payload| {
            mini_payload.set(payload);
        }));
    }

    rsx! {
        div { class: "flex-1 min-h-0 w-full flex flex-col overflow-hidden bg-background",
            // Top Bar
            div { class: "shrink-0 bg-background/95 backdrop-blur-sm border-b border-border px-4 py-3 pt-safe-top lg:pt-3",
                div { class: "flex items-center gap-3",
                    Link {
                        to: crate::route_paths::videos_live(),
                        class: "p-2 hover:bg-accent rounded-lg transition-colors shrink-0",
                        title: "Back to Live Streams",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "flex-1 min-w-0",
                        if let Some(ref meta) = active_meta {
                            {
                                let eff: StreamStatus = meta.effective_status(now_secs).into();
                                rsx! {
                                    div { class: "flex items-center gap-2 min-w-0",
                                        h1 { class: "text-base sm:text-lg font-bold truncate",
                                            "{meta.title.as_deref().unwrap_or(\"Live Stream\")}"
                                        }
                                        {render_status_badge(&eff, meta.has_replay())}
                                    }
                                }
                            }
                        } else {
                            h1 { class: "text-base sm:text-lg font-bold", "Live Stream" }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if is_owner_or_host {
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-accent hover:bg-accent/80 text-xs font-semibold transition",
                                onclick: move |_| show_edit_modal.set(true),
                                "Manage"
                            }
                            button {
                                r#type: "button",
                                class: "hidden sm:inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-purple-600 hover:bg-purple-700 text-white text-xs font-semibold transition",
                                onclick: move |_| show_raid_modal.set(true),
                                SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                "Raid"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "hidden lg:inline-flex px-2.5 py-1.5 rounded-lg hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition",
                            onclick: move |_| chat_visible.toggle(),
                            if show_chat { "Hide Chat" } else { "Show Chat" }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 hover:bg-accent rounded-lg transition-colors",
                            title: "Refresh stream",
                            onclick: handle_refresh,
                            disabled: *loading.read(),
                            if *loading.read() {
                                span { class: "inline-block w-4 h-4 border-2 border-foreground border-t-transparent rounded-full animate-spin" }
                            } else {
                                RefreshIcon { class: "w-4 h-4" }
                            }
                        }
                    }
                }
            }

            // Body
            div { class: "flex-1 min-h-0 overflow-hidden",
                if *loading.read() && active_meta.is_none() && error.read().is_none() {
                    div { class: "flex items-center justify-center h-full",
                        div { class: "flex flex-col items-center gap-3",
                            div { class: "w-10 h-10 border-4 border-primary border-t-transparent rounded-full animate-spin" }
                            p { class: "text-sm text-muted-foreground", "Loading stream..." }
                        }
                    }
                } else if let Some(error_msg) = error.read().as_ref() {
                    div { class: "flex items-center justify-center h-full",
                        div { class: "text-center p-6 max-w-md space-y-3",
                            WarningTriangleAltIcon { class: "w-14 h-14 text-red-500 mx-auto".to_string() }
                            h2 { class: "text-xl font-bold", "Error Loading Stream" }
                            p { class: "text-sm text-muted-foreground", "{error_msg}" }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold rounded-lg transition",
                                onclick: handle_refresh,
                                "Try Again"
                            }
                        }
                    }
                } else if let Some(ref meta) = active_meta
                    && let Some(ref event) = active_event
                {
                    {
                        let eff: StreamStatus = meta.effective_status(now_secs).into();
                        let zap_splits = nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice());
                        let zapraiser_target = nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice());
                        let can_receive_zaps = host_lud16.is_some() || host_lud06.is_some() || !zap_splits.is_empty();
                        let cover_url = meta
                            .image
                            .as_deref()
                            .filter(|u| is_valid_http_url(u))
                            .map(str::to_string);

                        // Determine playback URL + fallbacks + live/replay mode
                        // Always prefer non-`moq://` HTTP(S) streams when multiple URLs exist,
                        // and route `moq://`-only broadcasts to an explicit MoQ notice stage.
                        let (play_url_opt, fallbacks, moq_only_url, is_replay_mode) = match eff {
                            StreamStatus::Live => {
                                let (primary, fbs, moq_url) =
                                    live_store::select_playable_streaming_urls(&meta.streaming_urls);
                                let moq_only = if primary.is_none() { moq_url } else { None };
                                (primary, fbs, moq_only, false)
                            }
                            StreamStatus::Ended if meta.has_replay() => {
                                let primary = meta.recording_url.clone();
                                let fbs = meta
                                    .recording_urls
                                    .iter()
                                    .skip(1)
                                    .cloned()
                                    .collect::<Vec<_>>();
                                (primary, fbs, None, true)
                            }
                            _ => (None, Vec::new(), None, false),
                        };

                        let subtitle = format_stream_subtitle(meta, eff, false, now_secs);
                        let clips_list = stream_clips.read().clone();
                        let raid_ev_opt = latest_raid.read().clone();
                        let goal_opt = resolved_goal.read().clone();
                        let active_tab = *info_tab.read();
                        let raid_author_hex = event.pubkey.to_hex();
                        let raid_stream_coord = meta.coordinate.clone();
                        let raid_meta_for_cb = meta.clone();
                        let raid_author_for_cb = raid_author_hex.clone();
                        let raid_coord_for_cb = raid_stream_coord.clone();
                        let cw_reason = meta.content_warning.as_deref().map(|r| {
                            let trimmed = r.trim();
                            if trimmed.is_empty() {
                                "Sensitive Content".to_string()
                            } else {
                                trimmed.to_string()
                            }
                        });

                        #[cfg(feature = "marketplace")]
                        let shop_list = shop_products.read().clone();

                        rsx! {
                            div {
                                class: if is_theater {
                                    "flex flex-col h-full overflow-y-auto scrollbar-minimal"
                                } else {
                                    "flex flex-col lg:flex-row h-full overflow-hidden"
                                },
                                // Main Video & Info Column
                                div {
                                    class: if is_theater {
                                        "w-full shrink-0"
                                    } else {
                                        "lg:flex-1 flex flex-col overflow-hidden lg:overflow-y-auto scrollbar-minimal min-h-0"
                                    },
                                    div { class: "p-3 sm:p-4 space-y-3.5",
                                        // Raid Alert Banner (authorized outgoing host raids only)
                                        if let Some(ref raid_ev) = raid_ev_opt
                                            && crate::components::live::chat::is_authorized_outgoing_raid(
                                                raid_ev,
                                                &raid_author_hex,
                                                &raid_stream_coord,
                                                Some(meta),
                                            )
                                        {
                                            LiveRaidCard { event: raid_ev.clone(), compact: false }
                                        }

                                        // Video Player / Countdown / Ended Stage inside NIP-36 SensitiveGuard
                                        SensitiveGuard {
                                            reason: cw_reason.map(Some),
                                            if let Some(ref play_url) = play_url_opt {
                                                LiveStreamPlayer {
                                                    stream_url: play_url.clone(),
                                                    fallback_urls: fallbacks,
                                                    poster: cover_url.clone(),
                                                    autoplay: true,
                                                    is_live: !is_replay_mode,
                                                    theater_mode: is_theater,
                                                    on_toggle_theater: Some(on_toggle_theater_cb),
                                                    on_minimize: Some(on_minimize_cb),
                                                }
                                            } else if let Some(ref moq_url) = moq_only_url {
                                                {render_moq_stream_notice(moq_url, cover_url.as_deref(), toast)}
                                            } else {
                                                {render_no_stream_placeholder(&eff, meta.starts, cover_url.as_deref(), now_secs)}
                                            }
                                        }

                                        // Host & Action Bar
                                        div { class: "flex flex-wrap items-center justify-between gap-3",
                                            div { class: "flex items-center gap-3 min-w-0 flex-1",
                                                Link {
                                                    to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&host_pubkey_hex))),
                                                    class: "flex items-center gap-3 min-w-0 group",
                                                    div {
                                                        class: if eff == StreamStatus::Live {
                                                            "p-0.5 rounded-full ring-2 ring-red-500 shrink-0"
                                                        } else {
                                                            "shrink-0"
                                                        },
                                                        UserAvatar {
                                                            picture: host_picture.clone(),
                                                            name: host_name.clone(),
                                                            class: "w-11 h-11 rounded-full".to_string(),
                                                        }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "font-bold text-sm sm:text-base flex items-center gap-1 group-hover:text-primary transition truncate",
                                                            span { class: "truncate", "{host_name}" }
                                                            if meta.host_verified {
                                                                span {
                                                                    class: "text-emerald-500 shrink-0",
                                                                    title: "Verified NIP-53 Host",
                                                                    CheckCircleSolidIcon { class: "w-4 h-4".to_string() }
                                                                }
                                                            }
                                                        }
                                                        div { class: "text-xs text-muted-foreground flex items-center gap-1.5 truncate",
                                                            if meta.current_participants.is_some()
                                                                && eff == StreamStatus::Live
                                                            {
                                                                MiniStreamCardIcon { class: "w-3.5 h-3.5 text-red-500 shrink-0".to_string() }
                                                            }
                                                            span { class: "truncate", "{subtitle}" }
                                                        }
                                                    }
                                                }

                                                // Follow button (hidden for self)
                                                if has_signer() && !is_owner_or_host && !host_pubkey_hex.is_empty() {
                                                    button {
                                                        r#type: "button",
                                                        disabled: *follow_action.is_loading.read() || *follow_action.is_updating.read(),
                                                        class: if *follow_action.is_following.read() {
                                                            "px-3 py-1.5 rounded-full bg-accent hover:bg-accent/80 text-xs font-semibold transition shrink-0"
                                                        } else {
                                                            "px-3.5 py-1.5 rounded-full bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition shrink-0"
                                                        },
                                                        onclick: move |_| follow_action.toggle.call(()),
                                                        if *follow_action.is_following.read() { "Following" } else { "Follow" }
                                                    }
                                                }
                                            }

                                            // Action buttons (Zap, Share, Announce, Info toggle on mobile)
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-amber-500/15 hover:bg-amber-500/25 text-amber-600 dark:text-amber-400 text-xs font-bold transition disabled:opacity-40 disabled:cursor-not-allowed",
                                                    title: if !has_signer() {
                                                        "Sign in to Zap"
                                                    } else if !can_receive_zaps {
                                                        "Streamer hasn't set up a Lightning address"
                                                    } else {
                                                        "Send Zap"
                                                    },
                                                    disabled: !has_signer() || !can_receive_zaps,
                                                    onclick: move |_| show_zap_modal.set(true),
                                                    ZapIcon { class: "w-4 h-4".to_string() }
                                                    if total_stream_zaps > 0 {
                                                        "{format_sats_compact(total_stream_zaps)}"
                                                    } else {
                                                        "Zap"
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "p-2 rounded-full hover:bg-accent transition",
                                                    title: "Share stream",
                                                    onclick: move |_| show_share_modal.set(true),
                                                    ShareIcon { class: "w-4 h-4".to_string() }
                                                }
                                                if is_owner_or_host {
                                                    {
                                                        let naddr_ann = meta.naddr();
                                                        let title_ann = meta.title.clone().unwrap_or_else(|| "Live Stream".to_string());
                                                        rsx! {
                                                            button {
                                                                r#type: "button",
                                                                class: "hidden sm:inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-accent hover:bg-accent/80 text-xs font-semibold transition",
                                                                title: "Publish a kind-1 note announcing this live stream to your followers",
                                                                onclick: move |_| {
                                                                    let n = naddr_ann.clone();
                                                                    let t = title_ann.clone();
                                                                    spawn(async move {
                                                                        let content = format!("🔴 Going live now: {t}\n\nnostr:{n}");
                                                                        let builder = EventBuilder::new(Kind::TextNote, content);
                                                                        match crate::stores::publish_queue::enqueue_builder(
                                                                            builder,
                                                                            crate::stores::publish_queue::types::QueueEventType::Note,
                                                                        )
                                                                        .await
                                                                        {
                                                                            Ok(_) => toast.info(
                                                                                "Live announcement posted to your feed!".to_string(),
                                                                                ToastOptions::new(),
                                                                            ),
                                                                            Err(e) => toast.error(
                                                                                format!("Failed to post announcement: {e}"),
                                                                                ToastOptions::new(),
                                                                            ),
                                                                        }
                                                                    });
                                                                },
                                                                SendIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Announce"
                                                            }
                                                        }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "lg:hidden px-2.5 py-1.5 rounded-full bg-accent text-xs font-medium",
                                                    onclick: move |_| mobile_info_open.toggle(),
                                                    if *mobile_info_open.read() { "Hide Info" } else { "Details" }
                                                }
                                            }
                                        }

                                        // NIP-75 Zap Goal Header
                                        if let Some(ref goal) = goal_opt {
                                            {
                                                let pct = ((goal.raised_sats as f64 / goal.target_sats.max(1) as f64) * 100.0).min(100.0);
                                                rsx! {
                                                    div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2",
                                                        div { class: "flex items-center justify-between gap-2 text-xs",
                                                            div { class: "font-semibold truncate flex items-center gap-1.5",
                                                                FlameIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                                                span { class: "truncate", "{goal.title}" }
                                                            }
                                                            div { class: "flex items-center gap-2 shrink-0",
                                                                span { class: "font-bold text-amber-600 dark:text-amber-400 tabular-nums",
                                                                    "{format_sats_compact(goal.raised_sats)} / {format_sats_compact(goal.target_sats)} sats ({pct:.0}%)"
                                                                }
                                                                if has_signer() {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-500 hover:bg-amber-600 text-black font-bold text-[11px] transition",
                                                                        onclick: move |_| show_goal_zap_modal.set(true),
                                                                        ZapIcon { class: "w-3 h-3".to_string() }
                                                                        "Zap Goal"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        div { class: "h-2 rounded-full bg-muted overflow-hidden",
                                                            div {
                                                                class: "h-full bg-gradient-to-r from-amber-500 to-orange-500 transition-all duration-300",
                                                                style: "width: {pct:.1}%",
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else if let Some(target_sats) = zapraiser_target {
                                            {
                                                let pct = ((total_stream_zaps as f64 / target_sats.max(1) as f64) * 100.0).min(100.0);
                                                rsx! {
                                                    div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-1.5",
                                                        div { class: "flex items-center justify-between text-xs",
                                                            span { class: "inline-flex items-center gap-1 font-semibold",
                                                                ZapIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                                                "ZapRaiser Goal"
                                                            }
                                                            span { class: "font-bold text-amber-600 dark:text-amber-400 tabular-nums",
                                                                "{format_sats_compact(total_stream_zaps)} / {format_sats_compact(target_sats)} sats ({pct:.0}%)"
                                                            }
                                                        }
                                                        div { class: "h-2 rounded-full bg-muted overflow-hidden",
                                                            div {
                                                                class: "h-full bg-amber-500 transition-all duration-300",
                                                                style: "width: {pct:.1}%",
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Top Zappers Leaderboard
                                        if !top_zappers.is_empty() {
                                            div { class: "flex items-center gap-2 overflow-x-auto scrollbar-hide py-0.5",
                                                span { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground shrink-0",
                                                    "Top Zappers"
                                                }
                                                for (rank, entry) in top_zappers.iter().enumerate() {
                                                    TopZapperPill {
                                                        key: "{entry.bucket_key}",
                                                        rank: rank + 1,
                                                        entry: entry.clone(),
                                                    }
                                                }
                                            }
                                        }

                                        // Info / Clips / Live Shop Tabs (always visible on desktop, expandable on mobile)
                                        div {
                                            class: if *mobile_info_open.read() {
                                                "space-y-3 pt-1 border-t border-border"
                                            } else {
                                                "hidden lg:block space-y-3 pt-1 border-t border-border"
                                            },
                                            div { class: "flex items-center gap-2 border-b border-border/70 pb-2",
                                                button {
                                                    r#type: "button",
                                                    class: if active_tab == ViewerInfoTab::About {
                                                        "px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold"
                                                    } else {
                                                        "px-3 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition"
                                                    },
                                                    onclick: move |_| info_tab.set(ViewerInfoTab::About),
                                                    "About"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if active_tab == ViewerInfoTab::Clips {
                                                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold"
                                                    } else {
                                                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition"
                                                    },
                                                    onclick: move |_| info_tab.set(ViewerInfoTab::Clips),
                                                    FilmIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Clips ({clips_list.len()})"
                                                }
                                                if linked_recipe_coord.is_some() {
                                                    button {
                                                        r#type: "button",
                                                        class: if active_tab == ViewerInfoTab::Recipe {
                                                            "px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold"
                                                        } else {
                                                            "px-3 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition"
                                                        },
                                                        onclick: move |_| info_tab.set(ViewerInfoTab::Recipe),
                                                        "Live Recipe"
                                                    }
                                                }
                                                {
                                                    #[cfg(feature = "marketplace")]
                                                    {
                                                        if !meta.product_coords.is_empty() {
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: if active_tab == ViewerInfoTab::Shop {
                                                                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold"
                                                                    } else {
                                                                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition"
                                                                    },
                                                                    onclick: move |_| info_tab.set(ViewerInfoTab::Shop),
                                                                    ShoppingBagIcon { class: "w-3.5 h-3.5".to_string() }
                                                                    "Live Shop ({shop_list.len()})"
                                                                }
                                                            }
                                                        } else {
                                                            rsx! {}
                                                        }
                                                    }
                                                    #[cfg(not(feature = "marketplace"))]
                                                    {
                                                        rsx! {}
                                                    }
                                                }
                                            }

                                            match active_tab {
                                                ViewerInfoTab::About => rsx! {
                                                    div { class: "space-y-3",
                                                        if let Some(ref summary) = meta.summary
                                                            && !summary.is_empty()
                                                        {
                                                            p { class: "text-sm text-foreground/90 whitespace-pre-wrap",
                                                                "{summary}"
                                                            }
                                                        }
                                                        if !meta.tags.is_empty() {
                                                            div { class: "flex flex-wrap gap-1.5",
                                                                for tag in meta.tags.iter() {
                                                                    Link {
                                                                        key: "{tag}",
                                                                        to: crate::route_paths::videos_live_tag(&(tag.clone())),
                                                                        class: "px-2.5 py-0.5 bg-accent hover:bg-accent/80 text-primary rounded-full text-xs font-medium transition",
                                                                        "#{tag}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        if !meta.participants.is_empty() {
                                                            div { class: "space-y-1.5",
                                                                div { class: "text-xs font-semibold text-muted-foreground",
                                                                    "Participants ({meta.participants.len()})"
                                                                }
                                                                div { class: "flex flex-wrap gap-2",
                                                                    for p in meta.participants.iter().take(12) {
                                                                        ViewerParticipantBadge {
                                                                            key: "{p.pubkey}",
                                                                            pubkey: p.pubkey.clone(),
                                                                            role: p.role.clone(),
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                },
                                                ViewerInfoTab::Recipe => rsx! {
                                                    if let Some(ref coord) = linked_recipe_coord {
                                                        LiveStreamRecipePanel { coord: coord.clone() }
                                                    }
                                                },
                                                ViewerInfoTab::Clips => rsx! {
                                                    if clips_list.is_empty() {
                                                        div { class: "text-xs text-muted-foreground py-4",
                                                            "No clips captured for this stream yet."
                                                        }
                                                    } else {
                                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                                            for clip_ev in clips_list.iter() {
                                                                LiveClipCard {
                                                                    key: "{clip_ev.id}",
                                                                    event: clip_ev.clone(),
                                                                }
                                                            }
                                                        }
                                                    }
                                                },
                                                #[cfg(feature = "marketplace")]
                                                ViewerInfoTab::Shop => rsx! {
                                                    if shop_list.is_empty() {
                                                        div { class: "text-xs text-muted-foreground py-4",
                                                            "Loading pinned shop items..."
                                                        }
                                                    } else {
                                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                                            for prod in shop_list.iter() {
                                                                ShopProductCard {
                                                                    key: "{prod.naddr}",
                                                                    product: prod.clone(),
                                                                }
                                                            }
                                                        }
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }

                                // Live Chat Panel
                                if show_chat {
                                    div {
                                        class: if is_theater {
                                            "w-full h-[460px] border-t border-border flex flex-col overflow-hidden shrink-0"
                                        } else {
                                            "lg:w-96 xl:w-[400px] border-t lg:border-t-0 lg:border-l border-border flex-1 lg:flex-none min-h-0 flex flex-col overflow-hidden"
                                        },
                                        LiveChat {
                                            stream_author_pubkey: event.pubkey.to_hex(),
                                            stream_d_tag: meta.d_tag.clone(),
                                            stream_relays: meta.relays.clone(),
                                            stream_meta: Some(meta.clone()),
                                            stream_event: Some(event.clone()),
                                            on_quick_zap: (has_signer() && can_receive_zaps)
                                                .then_some(on_quick_zap_cb),
                                            on_pin_message: pin_handler,
                                            on_raid_detected: move |ev: Event| {
                                                if !crate::components::live::chat::is_authorized_outgoing_raid(
                                                    &ev,
                                                    &raid_author_for_cb,
                                                    &raid_coord_for_cb,
                                                    Some(&raid_meta_for_cb),
                                                ) {
                                                    return;
                                                }
                                                let newer = latest_raid
                                                    .peek()
                                                    .as_ref()
                                                    .is_none_or(|prev| ev.created_at >= prev.created_at);
                                                if newer {
                                                    latest_raid.set(Some(ev));
                                                }
                                            },
                                            on_clip_detected: move |ev: Event| {
                                                let mut clips = stream_clips.write();
                                                if !clips.iter().any(|c| c.id == ev.id) {
                                                    clips.insert(0, ev);
                                                    clips.truncate(24);
                                                }
                                            },
                                            on_verified_zap: move |contrib: LiveZapContribution| {
                                                zap_contributions
                                                    .write()
                                                    .entry(contrib.receipt_id.clone())
                                                    .or_insert(contrib);
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Stream Zap Modal (attaches NIP-53 `a` tag + stream relays so zaps appear in live chat!)
            if *show_zap_modal.read()
                && let Some(ref meta) = active_meta
                && let Some(ref event) = active_event
            {
                ZapModal {
                    recipient_pubkey: host_pubkey_hex.clone(),
                    recipient_name: host_name.clone(),
                    lud16: host_lud16.clone(),
                    lud06: host_lud06.clone(),
                    event_id: Some(event.id.to_hex()),
                    relay_hints: (!meta.relays.is_empty()).then(|| meta.relays.clone()),
                    extra_tags: vec![Tag::custom("a", [meta.coordinate.clone()])],
                    zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                    zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                    zapraiser_raised_sats: total_stream_zaps,
                    on_close: move |_| show_zap_modal.set(false),
                }
            }

            // NIP-75 Zap Goal Modal — route strictly to the goal author's profile & NIP-75 relays.
            if *show_goal_zap_modal.read()
                && let Some(ref goal) = *resolved_goal.read()
            {
                ZapModal {
                    recipient_pubkey: goal.event.pubkey.to_hex(),
                    recipient_name: goal.recipient_name.clone(),
                    lud16: goal.lud16.clone(),
                    lud06: goal.lud06.clone(),
                    event_id: Some(goal.event_id.clone()),
                    relay_hints: (!goal.relays.is_empty()).then(|| goal.relays.clone()),
                    subtitle: Some(goal.title.clone()),
                    on_close: move |_| show_goal_zap_modal.set(false),
                }
            }

            // Share Modal
            if *show_share_modal.read()
                && let Some(ref event) = active_event
            {
                ShareModal {
                    target: ShareTarget::event(&event.clone(), None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }

            // Host Studio Edit / Lifecycle Modal
            if *show_edit_modal.read()
                && let Some(ref event) = active_event
                && let Some(ref meta) = active_meta
            {
                HostStreamManageModal {
                    event: event.clone(),
                    meta: meta.clone(),
                    on_updated: move |updated: Event| {
                        live_store::record_observed_live_streams(std::slice::from_ref(&updated));
                        fetched_event.set(Some(updated));
                        show_edit_modal.set(false);
                        toast.info("Stream updated".to_string(), ToastOptions::new());
                    },
                    on_close: move |_| show_edit_modal.set(false),
                }
            }

            // Host Raid Modal (kind 1312)
            if *show_raid_modal.read()
                && let Some(ref meta) = active_meta
            {
                HostRaidModal {
                    source_coord: meta.coordinate.clone(),
                    stream_relays: meta.relays.clone(),
                    on_raided: move |raid_ev: Event| {
                        latest_raid.set(Some(raid_ev));
                        show_raid_modal.set(false);
                        toast.info("Raid launched!".to_string(), ToastOptions::new());
                    },
                    on_close: move |_| show_raid_modal.set(false),
                }
            }
        }
    }
}

#[component]
fn TopZapperPill(rank: usize, entry: TopZapperEntry) -> Element {
    let meta = use_author_metadata(if entry.is_anonymous {
        String::new()
    } else {
        entry.bucket_key.clone()
    });
    let name = if entry.is_anonymous {
        "Anonymous".to_string()
    } else {
        meta.read()
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&entry.bucket_key))
    };
    let pic = if entry.is_anonymous {
        None
    } else {
        meta.read()
            .as_ref()
            .and_then(|m| m.picture.as_ref().map(|u| u.to_string()))
    };
    let ring = match rank {
        1 => "border-amber-400 bg-amber-500/15",
        2 => "border-zinc-400 bg-muted/80",
        3 => "border-orange-500/60 bg-orange-500/10",
        _ => "border-border bg-card",
    };

    if entry.is_anonymous {
        rsx! {
            div { class: "shrink-0 inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-xs {ring}",
                span { class: "font-medium", "{name}" }
                span { class: "inline-flex items-center gap-0.5 font-bold text-amber-500",
                    ZapIcon { class: "w-3 h-3".to_string() }
                    "{format_sats_compact(entry.total_sats)}"
                }
            }
        }
    } else {
        rsx! {
            Link {
                to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&entry.bucket_key))),
                class: "shrink-0 inline-flex items-center gap-1.5 pl-1 pr-2.5 py-0.5 rounded-full border hover:border-primary transition text-xs {ring}",
                UserAvatar {
                    picture: pic,
                    name: name.clone(),
                    class: "w-5 h-5 rounded-full".to_string(),
                }
                span { class: "font-medium max-w-[90px] truncate", "{name}" }
                span { class: "inline-flex items-center gap-0.5 font-bold text-amber-500",
                    ZapIcon { class: "w-3 h-3".to_string() }
                    "{format_sats_compact(entry.total_sats)}"
                }
            }
        }
    }
}

#[component]
fn ViewerParticipantBadge(pubkey: String, role: LiveParticipantRole) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let pic = meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    rsx! {
        Link {
            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&pubkey))),
            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted/70 hover:bg-accent text-xs transition",
            UserAvatar {
                picture: pic,
                name: name.clone(),
                class: "w-5 h-5 rounded-full".to_string(),
            }
            span { class: "font-medium", "{name}" }
            span { class: "text-[10px] text-muted-foreground", "{role.label()}" }
        }
    }
}

/// Host modal to live-edit title, summary, tags, status (`planned`/`live`/`ended`),
/// and optional `recording` VOD URL while preserving the same `d` tag and untouched tags.
#[component]
fn HostStreamManageModal(
    event: Event,
    meta: ParsedLiveStream,
    on_updated: EventHandler<Event>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut title = use_signal(|| meta.title.clone().unwrap_or_default());
    let mut summary = use_signal(|| meta.summary.clone().unwrap_or_default());
    let mut status = use_signal(|| meta.raw_status.as_str().to_string());
    let mut streaming_url = use_signal(|| meta.streaming_url.clone().unwrap_or_default());
    let mut recording_url = use_signal(|| meta.recording_url.clone().unwrap_or_default());
    let mut tags_input = use_signal(|| meta.tags.join(", "));
    let mut saving = use_signal(|| false);
    let mut err_msg = use_signal(|| None::<String>);

    let ev_base = event.clone();
    let handle_save = move |_| {
        if *saving.peek() {
            return;
        }
        saving.set(true);
        err_msg.set(None);
        let ev_base = ev_base.clone();
        let title_v = title.read().trim().to_string();
        let summary_v = summary.read().trim().to_string();
        let status_v = status.read().trim().to_string();
        let streaming_v = streaming_url.read().trim().to_string();
        let recording_v = recording_url.read().trim().to_string();
        let tags_v = tags_input.read().clone();

        spawn(async move {
            match republish_stream_edits(
                &ev_base,
                &title_v,
                &summary_v,
                &status_v,
                &streaming_v,
                &recording_v,
                &tags_v,
            )
            .await
            {
                Ok(updated) => {
                    saving.set(false);
                    on_updated.call(updated);
                }
                Err(e) => {
                    err_msg.set(Some(e));
                    saving.set(false);
                }
            }
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            on_close: move |_| {
                if !*saving.peek() {
                    on_close.call(());
                }
            },
            div { class: "space-y-4",
                DialogTitle { "Manage Live Stream" }
                if let Some(ref err) = *err_msg.read() {
                    div { class: "p-3 rounded-lg bg-destructive/10 text-destructive text-xs",
                        "{err}"
                    }
                }
                div { class: "space-y-3",
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Status" }
                        select {
                            class: "w-full px-3 py-2 text-sm bg-input border border-border rounded-lg",
                            value: "{status.read()}",
                            onchange: move |e| status.set(e.value()),
                            option { value: "planned", "Planned (Upcoming)" }
                            option { value: "live", "Live (Broadcasting now)" }
                            option { value: "ended", "Ended (Finished)" }
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Title" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-sm bg-input border border-border rounded-lg",
                            value: "{title.read()}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Description" }
                        textarea {
                            class: "w-full px-3 py-2 text-sm bg-input border border-border rounded-lg min-h-[80px]",
                            value: "{summary.read()}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Streaming URL (HLS .m3u8)" }
                        input {
                            r#type: "url",
                            class: "w-full px-3 py-2 text-xs font-mono bg-input border border-border rounded-lg",
                            value: "{streaming_url.read()}",
                            oninput: move |e| streaming_url.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "VOD Recording URL (for replays when ended)" }
                        input {
                            r#type: "url",
                            class: "w-full px-3 py-2 text-xs font-mono bg-input border border-border rounded-lg",
                            placeholder: "https://example.com/replay.mp4 or .m3u8",
                            value: "{recording_url.read()}",
                            oninput: move |e| recording_url.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Tags (comma-separated)" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-sm bg-input border border-border rounded-lg",
                            value: "{tags_input.read()}",
                            oninput: move |e| tags_input.set(e.value()),
                        }
                    }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg bg-accent hover:bg-accent/80 text-sm font-medium",
                        disabled: *saving.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold disabled:opacity-50",
                        disabled: *saving.read() || title.read().trim().is_empty(),
                        onclick: handle_save,
                        if *saving.read() { "Saving..." } else { "Save Changes" }
                    }
                }
            }
        }
    }
}

/// Host modal to launch a Kind 1312 Live Stream Raid to another NIP-53 stream.
#[component]
fn HostRaidModal(
    source_coord: String,
    stream_relays: Vec<String>,
    on_raided: EventHandler<Event>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut target_input = use_signal(String::new);
    let mut message = use_signal(|| "Raid incoming!".to_string());
    let mut sending = use_signal(|| false);
    let mut err_msg = use_signal(|| None::<String>);

    let handle_raid = move |_| {
        if *sending.peek() {
            return;
        }
        let raw_target = target_input.read().trim().to_string();
        let target_coord = if raw_target.starts_with("30311:") {
            Some(raw_target.clone())
        } else {
            crate::utils::nips::nip19::parse_naddr(&raw_target)
                .ok()
                .filter(|p| p.kind == 30311)
                .map(|p| format!("30311:{}:{}", p.pubkey, p.identifier))
        };
        let Some(target_coord) = target_coord else {
            err_msg.set(Some("Enter a valid livestream naddr1… or 30311:pubkey:d coordinate".to_string()));
            return;
        };
        sending.set(true);
        err_msg.set(None);
        let src = source_coord.clone();
        let msg = message.read().trim().to_string();
        let relays = stream_relays.clone();
        spawn(async move {
            let primary_relay = relays.first().cloned().unwrap_or_default();
            let builder = EventBuilder::new(Kind::Custom(KIND_LIVE_RAID), msg)
                .tag(Tag::custom("a", vec![src, primary_relay.clone(), "root".to_string()]))
                .tag(Tag::custom("a", vec![target_coord, primary_relay, "mention".to_string()]))
                .tag(Tag::custom("alt", ["Live stream raid"]));
            match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                Ok(ev) => {
                    let targets = if relays.is_empty() { None } else { Some(relays) };
                    crate::stores::publish_queue::enqueue(
                        ev.clone(),
                        crate::stores::publish_queue::types::QueueEventType::Other("live_raid".to_string()),
                        targets,
                        HashMap::new(),
                    )
                    .await;
                    sending.set(false);
                    on_raided.call(ev);
                }
                Err(e) => {
                    err_msg.set(Some(format!("Failed to sign raid: {e}")));
                    sending.set(false);
                }
            }
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Sm,
            on_close: move |_| {
                if !*sending.peek() {
                    on_close.call(());
                }
            },
            div { class: "space-y-4",
                DialogTitle {
                    span { class: "inline-flex items-center gap-2",
                        SparklesIcon { class: "w-4 h-4 text-purple-500".to_string() }
                        "Launch Live Raid"
                    }
                }
                p { class: "text-xs text-muted-foreground",
                    "Send viewers to another live stream with a Kind 1312 raid banner."
                }
                if let Some(ref err) = *err_msg.read() {
                    div { class: "p-2.5 rounded-lg bg-destructive/10 text-destructive text-xs",
                        "{err}"
                    }
                }
                div { class: "space-y-3",
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Target Stream (naddr1…)" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-xs font-mono bg-input border border-border rounded-lg",
                            placeholder: "naddr1...",
                            value: "{target_input.read()}",
                            oninput: move |e| target_input.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Raid Message" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-sm bg-input border border-border rounded-lg",
                            value: "{message.read()}",
                            oninput: move |e| message.set(e.value()),
                        }
                    }
                }
                div { class: "flex justify-end gap-2",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-lg bg-accent text-sm font-medium",
                        disabled: *sending.read(),
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg bg-purple-600 hover:bg-purple-700 text-white text-sm font-semibold disabled:opacity-50",
                        disabled: *sending.read() || target_input.read().trim().is_empty(),
                        onclick: handle_raid,
                        if *sending.read() { "Raiding..." } else { "Launch Raid" }
                    }
                }
            }
        }
    }
}

/// Compute a strictly monotonic `created_at` timestamp for replaceable kind-30311
/// updates so relays never reject or drop rapid successive edits.
fn next_monotonic_created_at(prev_created_at_secs: u64, now_secs: u64) -> nostr::types::Timestamp {
    nostr::types::Timestamp::from(now_secs.max(prev_created_at_secs.saturating_add(1)))
}

/// Extract valid, deduplicated relay URLs from the stream event's `relays` tag(s).
fn extract_stream_relays(base: &Event) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut relays = Vec::new();
    for tag in base.tags.iter() {
        if tag.kind() != "relays" {
            continue;
        }
        for raw in tag.as_slice().iter().skip(1) {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty() || nostr::types::url::RelayUrl::parse(trimmed).is_err() {
                continue;
            }
            if seen.insert(trimmed.to_ascii_lowercase()) {
                relays.push(trimmed.to_string());
            }
        }
    }
    relays
}

fn build_stream_pinned_builder(
    base: &Event,
    pin_event_id: Option<&str>,
    now_secs: u64,
) -> EventBuilder {
    let mut tags: Vec<Tag> = base
        .tags
        .iter()
        .filter(|t| t.kind() != "pinned")
        .cloned()
        .collect();
    if let Some(pid) = pin_event_id {
        tags.push(Tag::custom("pinned", [pid]));
    }
    EventBuilder::new(Kind::LiveEvent, base.content.clone())
        .tags(tags)
        .custom_created_at(next_monotonic_created_at(
            base.created_at.as_secs(),
            now_secs,
        ))
}

#[allow(clippy::too_many_arguments)]
fn build_stream_edit_builder(
    base: &Event,
    title: &str,
    summary: &str,
    status: &str,
    streaming_url: &str,
    recording_url: &str,
    tags_csv: &str,
    now_secs: u64,
) -> EventBuilder {
    let prev_status = base
        .tags
        .iter()
        .find(|t| t.kind() == "status")
        .and_then(|t| t.content())
        .map(|s| s.trim().to_ascii_lowercase());
    let has_starts = base
        .tags
        .iter()
        .any(|t| t.kind() == "starts" && t.content().is_some_and(|s| !s.trim().is_empty()));
    let refresh_starts = status.eq_ignore_ascii_case("live")
        && (prev_status.as_deref() == Some("planned") || !has_starts);

    // Preserve secondary/backup `streaming` tags when editing primary stream fields.
    let secondary_streaming_tags: Vec<Tag> = base
        .tags
        .iter()
        .filter(|t| t.kind() == "streaming")
        .skip(1)
        .filter(|t| t.content().map(str::trim) != Some(streaming_url.trim()))
        .cloned()
        .collect();
    let replace_keys = ["title", "summary", "status", "streaming", "recording", "t", "ends"];
    let mut tags: Vec<Tag> = base
        .tags
        .iter()
        .filter(|t| {
            !replace_keys.contains(&t.kind()) && !(refresh_starts && t.kind() == "starts")
        })
        .cloned()
        .collect();
    tags.push(Tag::custom("title", [title]));
    if !summary.is_empty() {
        tags.push(Tag::custom("summary", [summary]));
    }
    if !streaming_url.is_empty() {
        tags.push(Tag::custom("streaming", [streaming_url]));
    }
    tags.extend(secondary_streaming_tags);
    if !recording_url.is_empty() {
        tags.push(Tag::custom("recording", [recording_url]));
    }
    tags.push(Tag::custom("status", [status]));
    if refresh_starts {
        tags.push(Tag::custom("starts", [now_secs.to_string()]));
    }
    if status == "ended" {
        tags.push(Tag::custom("ends", [now_secs.to_string()]));
    }
    let mut seen_tags = std::collections::HashSet::new();
    for raw_tag in tags_csv.split(',') {
        let norm = raw_tag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !norm.is_empty() && seen_tags.insert(norm.clone()) {
            tags.push(Tag::custom("t", [norm]));
        }
    }
    EventBuilder::new(Kind::LiveEvent, base.content.clone())
        .tags(tags)
        .custom_created_at(next_monotonic_created_at(
            base.created_at.as_secs(),
            now_secs,
        ))
}

async fn republish_stream_with_pinned(base: &Event, pin_event_id: Option<&str>) -> Result<Event, String> {
    let now_secs = crate::platform::timestamp::now_secs();
    let builder = build_stream_pinned_builder(base, pin_event_id, now_secs);
    let stream_relays = extract_stream_relays(base);
    crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("livestream".to_string()),
        &stream_relays,
    )
    .await
    .map_err(|e| e.to_string())
}

async fn republish_stream_edits(
    base: &Event,
    title: &str,
    summary: &str,
    status: &str,
    streaming_url: &str,
    recording_url: &str,
    tags_csv: &str,
) -> Result<Event, String> {
    let now_secs = crate::platform::timestamp::now_secs();
    let builder = build_stream_edit_builder(
        base,
        title,
        summary,
        status,
        streaming_url,
        recording_url,
        tags_csv,
        now_secs,
    );
    let stream_relays = extract_stream_relays(base);
    crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("livestream".to_string()),
        &stream_relays,
    )
    .await
    .map_err(|e| e.to_string())
}

fn render_status_badge(status: &StreamStatus, has_replay: bool) -> Element {
    match status {
        StreamStatus::Live => rsx! {
            span { class: "px-2 py-0.5 bg-red-600 text-white text-[11px] font-bold rounded uppercase shrink-0 flex items-center gap-1",
                span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                "LIVE"
            }
        },
        StreamStatus::Planned => rsx! {
            span { class: "px-2 py-0.5 bg-blue-600 text-white text-[11px] font-bold rounded uppercase shrink-0",
                "Upcoming"
            }
        },
        StreamStatus::Ended if has_replay => rsx! {
            span { class: "px-2 py-0.5 bg-emerald-600 text-white text-[11px] font-bold rounded uppercase shrink-0",
                "Replay"
            }
        },
        StreamStatus::Ended => rsx! {
            span { class: "px-2 py-0.5 bg-muted text-muted-foreground text-[11px] font-bold rounded uppercase shrink-0",
                "Ended"
            }
        },
    }
}

fn render_moq_stream_notice(
    moq_url: &str,
    cover_url: Option<&str>,
    toast: nostrblue_ui::toast::Toasts,
) -> Element {
    let url_for_copy = moq_url.to_string();
    rsx! {
        div { class: "relative w-full aspect-video bg-black rounded-lg overflow-hidden flex items-center justify-center",
            if let Some(url) = cover_url {
                img {
                    src: "{url}",
                    class: "absolute inset-0 w-full h-full object-cover opacity-30 blur-xs",
                    alt: "Stream cover",
                }
            }
            div { class: "relative z-10 text-center p-6 max-w-md flex flex-col items-center gap-2.5",
                div { class: "w-14 h-14 rounded-full bg-white/10 backdrop-blur-sm border border-white/15 flex items-center justify-center text-white",
                    RadioIcon { class: "w-7 h-7".to_string() }
                }
                span { class: "px-2.5 py-0.5 rounded-full bg-indigo-500/25 border border-indigo-400/40 text-indigo-200 text-[11px] font-semibold uppercase tracking-wide",
                    "MoQ Live Stream"
                }
                p { class: "text-white text-base sm:text-lg font-bold",
                    "WebTransport video playback coming soon"
                }
                p { class: "text-zinc-300 text-xs",
                    "This broadcast publishes a Media-over-QUIC (moq://) stream without an HLS/MP4 fallback. Copy the URL to open it in a MoQ player — live chat and zaps remain active."
                }
                button {
                    r#type: "button",
                    class: "mt-1 px-4 py-2 rounded-lg bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition cursor-pointer",
                    onclick: move |_| {
                        let u = url_for_copy.clone();
                        spawn(async move {
                            match crate::platform::clipboard::copy_to_clipboard(&u).await {
                                Ok(()) => toast.success(
                                    "Copied MoQ stream URL".to_string(),
                                    ToastOptions::new(),
                                ),
                                Err(e) => toast.error(
                                    format!("Failed to copy MoQ URL: {e}"),
                                    ToastOptions::new(),
                                ),
                            }
                        });
                    },
                    "Copy MoQ URL"
                }
            }
        }
    }
}

fn render_no_stream_placeholder(
    status: &StreamStatus,
    starts: Option<u64>,
    cover_url: Option<&str>,
    now_secs: u64,
) -> Element {
    let (message, sub, icon_kind) = match status {
        StreamStatus::Planned => {
            let sub = starts
                .filter(|&s| s > now_secs)
                .map(|s| format!("Starts in {}", format_stream_duration(s - now_secs)))
                .unwrap_or_else(|| "Stay tuned — the page will update automatically when live".to_string());
            ("Stream has not started yet", sub, "planned")
        }
        StreamStatus::Ended => (
            "This broadcast has ended",
            "No replay recording was attached to this stream".to_string(),
            "ended",
        ),
        StreamStatus::Live => (
            "Stream URL unavailable",
            "Waiting for host to publish a playable HLS/video URL".to_string(),
            "live",
        ),
    };
    rsx! {
        div { class: "relative w-full aspect-video bg-black rounded-lg overflow-hidden flex items-center justify-center",
            if let Some(url) = cover_url {
                img {
                    src: "{url}",
                    class: "absolute inset-0 w-full h-full object-cover opacity-35 blur-xs",
                    alt: "Stream cover",
                }
            }
            div { class: "relative z-10 text-center p-6 max-w-md flex flex-col items-center",
                div { class: "w-14 h-14 rounded-full bg-white/10 backdrop-blur-sm border border-white/15 flex items-center justify-center mb-3 text-white",
                    match icon_kind {
                        "planned" => rsx! { CalendarIcon { class: "w-7 h-7".to_string() } },
                        "ended" => rsx! { FilmIcon { class: "w-7 h-7".to_string() } },
                        _ => rsx! { RadioIcon { class: "w-7 h-7".to_string() } },
                    }
                }
                p { class: "text-white text-lg font-bold", "{message}" }
                p { class: "text-zinc-300 text-xs mt-1.5", "{sub}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;

    #[test]
    fn planned_to_live_refreshes_starts_and_enforces_monotonic_created_at() {
        let keys = Keys::generate();
        let base = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("stream-1"),
                Tag::custom("title", ["Scheduled Show"]),
                Tag::custom("status", ["planned"]),
                Tag::custom("starts", ["1700009999"]),
                Tag::custom(
                    "relays",
                    ["wss://stream.example.com/", "wss://backup.example.com"],
                ),
            ])
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .finalize(&keys)
            .unwrap();

        assert_eq!(
            extract_stream_relays(&base),
            vec![
                "wss://stream.example.com".to_string(),
                "wss://backup.example.com".to_string(),
            ]
        );

        // Even when wall clock equals previous created_at, monotonic floor bumps to prev + 1.
        let live_now = 1_700_000_500u64;
        let updated = build_stream_edit_builder(
            &base,
            "Now Live",
            "Going live!",
            "live",
            "https://cdn.example.com/live.m3u8",
            "",
            "nostr, #Nostr, live",
            live_now,
        )
        .finalize(&keys)
        .unwrap();

        assert_eq!(updated.created_at.as_secs(), 1_700_000_501);
        let starts: Vec<_> = updated
            .tags
            .iter()
            .filter(|t| t.kind() == "starts")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(starts, vec![live_now.to_string().as_str()]);
        let t_tags: Vec<_> = updated
            .tags
            .iter()
            .filter(|t| t.kind() == "t")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(t_tags, vec!["nostr", "live"]);

        // Subsequent live -> live edit preserves the live `starts` timestamp.
        let edited_live = build_stream_edit_builder(
            &updated,
            "Updated Title",
            "",
            "live",
            "https://cdn.example.com/live.m3u8",
            "",
            "nostr",
            1_700_000_600,
        )
        .finalize(&keys)
        .unwrap();
        assert_eq!(edited_live.created_at.as_secs(), 1_700_000_600);
        let starts_after: Vec<_> = edited_live
            .tags
            .iter()
            .filter(|t| t.kind() == "starts")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(starts_after, vec![live_now.to_string().as_str()]);

        // Pin update also respects monotonic created_at when clock lags behind base.
        let pinned = build_stream_pinned_builder(&edited_live, Some(&"ab".repeat(32)), 1_700_000_550)
            .finalize(&keys)
            .unwrap();
        assert_eq!(pinned.created_at.as_secs(), 1_700_000_601);
    }
}
