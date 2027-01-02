//! Live Chat for NIP-53 Kind 30311 streams.
//!
//! - Single combined multi-kind REQ (`[1311, 1312, 1313, 9735]`) per relay targeting `#a`
//! - Verified kind-9735 Superchat / Zap alert cards (color-tiered by sats)
//! - Inline Raid (`1312`) & Clip (`1313`) system cards
//! - Pinned message banner (`pinned` tag), Host/Mod/Speaker role badges, threaded replies (`e` tag)
//! - Viewer-side chat filter chips (`All` · `Zaps` · `Following`)
//! - Cross-platform auto-scroll via `document::eval` (Web + Desktop + Android) with scroll-pause pill
//! - Mobile expanded view backed by `Sheet` (zero raw `fixed inset-0` overlays)

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{MaximizeIcon, XIcon, ZapIcon};
use crate::components::live::{LiveClipCard, LiveRaidCard};
use crate::components::{
    EmojiPicker, RichContent, Sheet, SheetContent, SheetSide, SheetTitle, UserAvatar,
};
use crate::hooks::{
    use_author_metadata, use_mute_block_cache, use_relay_subscription, use_relay_subscription_to,
    use_stale_guard,
};
use crate::lifecycle::engagement_port;
use crate::stores::nostr_client::{self, get_client, HAS_SIGNER};
use crate::stores::profiles;
use crate::stores::relay::coverage::{cleanup_ephemeral_relays, connect_ephemeral_relays};
use crate::utils::custom_emoji::{build_custom_emoji_tags, EmojiSelection};
use crate::utils::format::format_sats_compact;
use crate::utils::profile_prefetch;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::{
    Event, EventBuilder, EventId, Filter, Kind, PublicKey, SingleLetterTag, Tag,
};
use nostr_sdk::relay::RelayCapabilities;
use nostrblue_protocol::nips::nip53::{
    LiveParticipantRole, ParsedLiveStream, KIND_LIVE_CLIP, KIND_LIVE_RAID,
};
use std::collections::HashSet;
use std::rc::Rc;

const MAX_CHAT_EVENTS: usize = 250;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum ChatFilterMode {
    #[default]
    All,
    Zaps,
    Following,
}

/// Verified zap contribution reported up to `LiveStreamViewer` for the Top Zappers leaderboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveZapContribution {
    pub receipt_id: String,
    pub sender_pubkey: Option<String>,
    pub sats: u64,
}

async fn js_is_near_bottom(element_id: &str, threshold_px: f64) -> bool {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"
        (() => {{
            const el = document.getElementById({id});
            if (!el) return true;
            return (el.scrollHeight - el.scrollTop - el.clientHeight) < {thr};
        }})()
        "#,
        id = id_json,
        thr = threshold_px
    );
    document::eval(&script)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

async fn js_scroll_to_bottom(element_id: &str) {
    let id_json = serde_json::to_string(element_id).unwrap_or_default();
    let script = format!(
        r#"
        (() => {{
            const el = document.getElementById({id});
            if (el) el.scrollTop = el.scrollHeight;
            return true;
        }})()
        "#,
        id = id_json
    );
    let _ = document::eval(&script).await;
}

fn collect_allowed_zap_recipients(
    stream_author_pubkey: &str,
    stream_meta: Option<&ParsedLiveStream>,
    stream_event: Option<&Event>,
) -> Vec<PublicKey> {
    let mut recipients: Vec<PublicKey> = Vec::new();
    let mut push_pk = |hex: &str| {
        if let Ok(pk) = PublicKey::parse(hex)
            && !recipients.contains(&pk)
        {
            recipients.push(pk);
        }
    };
    push_pk(stream_author_pubkey);
    if let Some(meta) = stream_meta {
        if let Some(ref host) = meta.host_pubkey {
            push_pk(host);
        }
        for p in &meta.participants {
            if matches!(p.role, LiveParticipantRole::Host | LiveParticipantRole::Owner) {
                push_pk(&p.pubkey);
            }
        }
    }
    if let Some(ev) = stream_event {
        for split in nostrblue_protocol::zap_splits::parse_zap_splits(ev.tags.as_slice()) {
            push_pk(&split.pubkey_hex);
        }
    }
    recipients
}

/// Authorize a `kind:1312` live stream raid event for the top Raid Banner.
///
/// A raid may trigger the stream's Raid Banner ONLY when:
/// 1. The event author is `stream_author_pubkey` (the `kind:30311` publisher) OR
///    a cryptographically verified NIP-53 `Host` participant of `stream_meta`.
/// 2. The event explicitly tags this stream coordinate with `"root"`
///    (`["a", stream_coord, ..., "root"]`) and points to a distinct target
///    stream (`to_coordinate != stream_coord`), blocking incoming raids and
///    spoofed third-party `kind:1312` events.
pub(crate) fn is_authorized_outgoing_raid(
    event: &Event,
    stream_author_pubkey: &str,
    stream_coord: &str,
    stream_meta: Option<&ParsedLiveStream>,
) -> bool {
    if event.kind.as_u16() != KIND_LIVE_RAID {
        return false;
    }
    let author_hex = event.pubkey.to_hex();
    let is_stream_author = author_hex.eq_ignore_ascii_case(stream_author_pubkey);
    let is_verified_host = stream_meta.is_some_and(|meta| {
        (meta.host_verified
            && meta
                .host_pubkey
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&author_hex)))
            || meta.participants.iter().any(|p| {
                p.role == LiveParticipantRole::Host
                    && p.is_verified
                    && p.pubkey.eq_ignore_ascii_case(&author_hex)
            })
    });
    if !is_stream_author && !is_verified_host {
        return false;
    }

    let has_explicit_root = event.tags.iter().any(|tag| {
        let slice = tag.as_slice();
        slice.first().map(|s| s.as_str()) == Some("a")
            && slice.get(1).map(|s| s.trim()) == Some(stream_coord)
            && slice
                .get(3)
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("root"))
    });
    if !has_explicit_root {
        return false;
    }

    let Some(raid) = nostrblue_protocol::nips::nip53::parse_live_raid(event) else {
        return false;
    };
    raid.from_coordinate.as_deref() == Some(stream_coord)
        && raid
            .to_coordinate
            .as_deref()
            .is_some_and(|dst| !dst.is_empty() && dst != stream_coord)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveChatSubMode {
    WaitingForStreamRelays,
    TargetedStreamRelays,
    PoolFallback,
}

fn resolve_live_chat_sub_mode(
    has_explicit_stream_relays: bool,
    stream_relays_settled: bool,
    has_connected_stream_relays: bool,
) -> LiveChatSubMode {
    if !has_explicit_stream_relays {
        LiveChatSubMode::PoolFallback
    } else if has_connected_stream_relays {
        LiveChatSubMode::TargetedStreamRelays
    } else if stream_relays_settled {
        LiveChatSubMode::PoolFallback
    } else {
        LiveChatSubMode::WaitingForStreamRelays
    }
}

fn build_room_filter(a_tag: &str) -> Filter {
    Filter::new()
        .kinds(vec![
            Kind::LiveEventMessage,
            Kind::Custom(KIND_LIVE_RAID),
            Kind::Custom(KIND_LIVE_CLIP),
            Kind::ZapReceipt,
        ])
        .custom_tag(SingleLetterTag::LOWERCASE_A, a_tag)
        .limit(MAX_CHAT_EVENTS)
}

#[component]
pub fn LiveChat(
    stream_author_pubkey: String,
    stream_d_tag: String,
    #[props(default)] stream_relays: Vec<String>,
    #[props(default)] stream_meta: Option<ParsedLiveStream>,
    #[props(default)] stream_event: Option<Event>,
    #[props(default)] on_quick_zap: Option<EventHandler<()>>,
    #[props(default)] on_pin_message: Option<EventHandler<String>>,
    #[props(default)] on_raid_detected: Option<EventHandler<Event>>,
    #[props(default)] on_clip_detected: Option<EventHandler<Event>>,
    #[props(default)] on_verified_zap: Option<EventHandler<LiveZapContribution>>,
) -> Element {
    let mut messages = use_signal(Vec::<Event>::new);
    let mut loading = use_signal(|| false);
    let mut message_input = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let mut expanded = use_signal(|| false);
    let mut filter_mode = use_signal(|| ChatFilterMode::All);
    let mut reply_to = use_signal(|| None::<Event>);
    let mut scroll_paused = use_signal(|| false);
    let mut unread_while_paused = use_signal(|| 0usize);

    let has_signer = use_memo(move || *HAS_SIGNER.read());
    let (_, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let stream_switch_guard = use_stale_guard();
    let chat_scroll_gen = use_stale_guard();

    let chat_container_id = format!(
        "live-chat-messages-{}-{}",
        stream_author_pubkey, stream_d_tag
    );
    let a_tag = format!("30311:{}:{}", stream_author_pubkey, stream_d_tag);
    let primary_relay_hint = stream_relays.first().cloned();

    let allowed_recipients = collect_allowed_zap_recipients(
        &stream_author_pubkey,
        stream_meta.as_ref(),
        stream_event.as_ref(),
    );

    let mut ephemeral_relays = use_signal(Vec::<String>::new);
    let mut connected_stream_relays = use_signal(Vec::<String>::new);
    let mut stream_relays_settled = use_signal(|| false);
    let connected_relays: std::sync::Arc<std::sync::Mutex<Vec<String>>> = use_hook(|| {
        std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()))
    });
    let has_explicit_stream_relays = !stream_relays.is_empty();

    // Prime LNURL provider pubkeys for allowed zap recipients so kind-9735 receipts verify cleanly.
    {
        let recip_for_prime = allowed_recipients.clone();
        use_effect(use_reactive(&recip_for_prime, move |recips| {
            if !recips.is_empty() {
                spawn(async move {
                    if let Some(port) = engagement_port() {
                        port.prime_zap_recipient_pubkeys(recips).await;
                    }
                });
            }
        }));
    }

    // Backfill chat + zaps + raids + clips on stream switch (stale-guarded!).
    {
        let connected_relays_clone = connected_relays.clone();
        let allowed_for_backfill = allowed_recipients.clone();
        let meta_for_backfill = stream_meta.clone();
        use_effect(use_reactive(
            (&stream_author_pubkey, &stream_d_tag, &stream_relays),
            move |(author, dtag, relays)| {
                let stamp = stream_switch_guard.bump();
                let tag = format!("30311:{}:{}", author, dtag);
                messages.set(Vec::new());
                connected_stream_relays.set(Vec::new());
                stream_relays_settled.set(false);
                reply_to.set(None);
                scroll_paused.set(false);
                unread_while_paused.set(0);
                loading.set(true);
                let connected_relays = connected_relays_clone.clone();
                let allowed = allowed_for_backfill.clone();
                let meta_snapshot = meta_for_backfill.clone();
                spawn(async move {
                    if PublicKey::parse(&author).is_err() {
                        if !stream_switch_guard.is_stale(stamp) {
                            loading.set(false);
                        }
                        return;
                    }
                    let Some(client) = get_client() else {
                        if !stream_switch_guard.is_stale(stamp) {
                            stream_relays_settled.set(true);
                            loading.set(false);
                        }
                        return;
                    };

                    let prev_ephemeral = {
                        let mut guard = connected_relays.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::take(&mut *guard)
                    };
                    if !prev_ephemeral.is_empty() {
                        cleanup_ephemeral_relays(&client, &prev_ephemeral).await;
                    }

                    let mut resolved_relays: Vec<String> = Vec::new();
                    if !relays.is_empty() {
                        let ephemeral = connect_ephemeral_relays(&client, &relays).await;
                        if stream_switch_guard.is_stale(stamp) {
                            if !ephemeral.newly_added.is_empty() {
                                cleanup_ephemeral_relays(&client, &ephemeral.newly_added).await;
                            }
                            return;
                        }
                        if !ephemeral.newly_added.is_empty() {
                            let mut guard =
                                connected_relays.lock().unwrap_or_else(|e| e.into_inner());
                            *guard = ephemeral.newly_added.clone();
                        }
                        resolved_relays = ephemeral.connected;
                        connected_stream_relays.set(resolved_relays.clone());
                    }
                    stream_relays_settled.set(true);
                    if resolved_relays.is_empty() {
                        resolved_relays = client
                            .relays()
                            .with_capabilities(RelayCapabilities::READ)
                            .await
                            .into_keys()
                            .map(|u| u.to_string())
                            .collect();
                    }
                    if stream_switch_guard.is_stale(stamp) {
                        return;
                    }
                    ephemeral_relays.set(resolved_relays.clone());

                    if !allowed.is_empty()
                        && let Some(port) = engagement_port()
                    {
                        port.prime_zap_recipient_pubkeys(allowed.clone()).await;
                    }

                    let filter = build_room_filter(&tag);
                    let targets: Vec<_> = resolved_relays
                        .iter()
                        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
                        .map(|u| (u, vec![filter.clone()]))
                        .collect();
                    let fetch_target = if targets.is_empty() {
                        nostr_client::FetchTarget::Auto(vec![filter])
                    } else {
                        nostr_client::FetchTarget::Targeted(targets)
                    };

                    match nostr_client::fetch_with_client(
                        &client,
                        fetch_target,
                        nostr_client::FetchProfile::Std,
                    )
                    .await
                    {
                        Ok(events) => {
                            if stream_switch_guard.is_stale(stamp) {
                                return;
                            }
                            let viewer_pk = crate::stores::auth_store::get_pubkey();
                            let mut sorted: Vec<Event> = events
                                .into_iter()
                                .filter(|ev| {
                                    if ev.kind == Kind::ZapReceipt {
                                        if let Some((zap, _)) = engagement_port().and_then(|p| {
                                            p.verified_zap_with_comment_for_coordinate(
                                                ev,
                                                Some(&tag),
                                                Some(&allowed),
                                            )
                                        }) {
                                            if let Some(ref cb) = on_verified_zap {
                                                cb.call(LiveZapContribution {
                                                    receipt_id: ev.id.to_hex(),
                                                    sender_pubkey: zap.sender.map(|s| s.to_hex()),
                                                    sats: zap.amount_sats,
                                                });
                                            }
                                            return true;
                                        }
                                        return false;
                                    }
                                    if ev.kind.as_u16() == KIND_LIVE_RAID {
                                        if is_authorized_outgoing_raid(
                                            ev,
                                            &author,
                                            &tag,
                                            meta_snapshot.as_ref(),
                                        ) {
                                            if let Some(ref cb) = on_raid_detected {
                                                cb.call(ev.clone());
                                            }
                                            return true;
                                        }
                                        return false;
                                    }
                                    if ev.kind.as_u16() == KIND_LIVE_CLIP {
                                        if let Some(ref cb) = on_clip_detected {
                                            cb.call(ev.clone());
                                        }
                                        return true;
                                    }
                                    let pk = ev.pubkey.to_hex();
                                    let trusted = viewer_pk
                                        .as_deref()
                                        .is_some_and(|me| me.eq_ignore_ascii_case(&pk))
                                        || nostr_client::is_following_cached(&pk)
                                        || crate::stores::social::wot_store::is_known_or_trusted(&pk);
                                    matches!(
                                        crate::stores::social::content_policy::check_broadcast_spam(
                                            ev, trusted
                                        ),
                                        nostrblue_protocol::anti_spam::SpamVerdict::Clean
                                    )
                                })
                                .collect();
                            sorted.sort_compact_by_key(|a| a.created_at);
                            if sorted.len() > MAX_CHAT_EVENTS {
                                sorted.drain(0..(sorted.len() - MAX_CHAT_EVENTS));
                            }
                            messages.set(sorted);
                        }
                        Err(e) => {
                            log::error!("Failed to fetch live chat stream: {e}");
                        }
                    }
                    if !stream_switch_guard.is_stale(stamp) {
                        loading.set(false);
                    }
                });
            },
        ));
    }

    // Real-time combined subscription (`[1311, 1312, 1313, 9735]`) on stream relays or pool.
    {
        let base_filter = if PublicKey::parse(&stream_author_pubkey).is_ok() {
            Some(build_room_filter(&a_tag))
        } else {
            None
        };
        let targeted_urls = connected_stream_relays.read().clone();
        let sub_mode = resolve_live_chat_sub_mode(
            has_explicit_stream_relays,
            *stream_relays_settled.read(),
            !targeted_urls.is_empty(),
        );
        let targeted_filter = if sub_mode == LiveChatSubMode::TargetedStreamRelays {
            base_filter.clone()
        } else {
            None
        };
        let pool_filter = if sub_mode == LiveChatSubMode::PoolFallback {
            base_filter
        } else {
            None
        };

        let sink = RoomIngestSink {
            on_verified_zap,
            on_raid_detected,
            on_clip_detected,
            messages,
            scroll_paused,
            unread_while_paused,
        };
        let a_tag_targeted = a_tag.clone();
        let allowed_targeted = allowed_recipients.clone();
        let author_targeted = stream_author_pubkey.clone();
        let meta_targeted = stream_meta.clone();
        use_relay_subscription_to(targeted_filter, None, targeted_urls, move |ev| {
            ingest_room_event(
                ev,
                &author_targeted,
                &a_tag_targeted,
                meta_targeted.as_ref(),
                &allowed_targeted,
                sink,
            );
        });
        let a_tag_pool = a_tag.clone();
        let allowed_pool = allowed_recipients.clone();
        let author_pool = stream_author_pubkey.clone();
        let meta_pool = stream_meta.clone();
        use_relay_subscription(pool_filter, move |ev| {
            ingest_room_event(
                ev,
                &author_pool,
                &a_tag_pool,
                meta_pool.as_ref(),
                &allowed_pool,
                sink,
            );
        });
    }

    // Ephemeral relay cleanup on drop
    {
        let ephemeral_cleanup = connected_relays.clone();
        use_drop(move || {
            let to_cleanup = ephemeral_cleanup
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !to_cleanup.is_empty() {
                crate::platform::spawn::spawn_forever_catch_unwind("live_chat_cleanup", async move {
                    if let Some(client) = get_client() {
                        cleanup_ephemeral_relays(&client, &to_cleanup).await;
                    }
                });
            }
        });
    }

    // Cross-platform auto-scroll (Web, Desktop, Android)
    let mut is_first_load = use_signal(|| true);
    use_effect(use_reactive(
        (&stream_author_pubkey, &stream_d_tag),
        move |_| {
            is_first_load.set(true);
            chat_scroll_gen.bump();
        },
    ));
    {
        let chat_id_for_scroll = chat_container_id.clone();
        use_effect(move || {
            let msg_count = messages.read().len();
            let container_id = chat_id_for_scroll.clone();
            let scroll_gen = chat_scroll_gen.bump();
            spawn(async move {
                crate::platform::timer::sleep_ms(50).await;
                if chat_scroll_gen.current() != scroll_gen || msg_count == 0 {
                    return;
                }
                let near_bottom = *is_first_load.peek()
                    || js_is_near_bottom(&container_id, 120.0).await;
                if near_bottom {
                    js_scroll_to_bottom(&container_id).await;
                    is_first_load.set(false);
                    scroll_paused.set(false);
                    unread_while_paused.set(0);
                } else {
                    scroll_paused.set(true);
                }
            });
        });
    }

    // Prefetch chat author profiles
    use_effect(move || {
        let msg_count = messages.read().len();
        if msg_count == 0 {
            return;
        }
        let current_messages = messages.peek().clone();
        spawn(async move {
            profile_prefetch::prefetch_event_authors(&current_messages).await;
        });
    });

    let perform_send = {
        let a_tag_send = a_tag.clone();
        let relay_hint_send = primary_relay_hint.clone();
        move |content: String, relays: Vec<String>, reply_parent: Option<Event>| {
            let tag_str = a_tag_send.clone();
            let hint_opt = relay_hint_send.clone();
            spawn(async move {
                if get_client().is_none() {
                    sending.set(false);
                    return;
                }
                let a_tag_vals = match hint_opt.as_deref() {
                    Some(h) if !h.is_empty() => vec![tag_str.clone(), h.to_string()],
                    _ => vec![tag_str.clone()],
                };
                let mut builder = EventBuilder::new(Kind::LiveEventMessage, content.clone())
                    .tag(Tag::custom("a", a_tag_vals))
                    .tags(build_custom_emoji_tags(&content));

                if let Some(parent) = reply_parent {
                    builder = builder.tag(Tag::custom(
                        "e",
                        vec![
                            parent.id.to_hex(),
                            hint_opt.clone().unwrap_or_default(),
                            "reply".to_string(),
                        ],
                    ));
                    builder = builder.tag(Tag::public_key(parent.pubkey));
                }

                match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                    Ok(event) => {
                        let target_relays = if relays.is_empty() { None } else { Some(relays) };
                        crate::stores::publish_queue::enqueue(
                            event.clone(),
                            crate::stores::publish_queue::types::QueueEventType::Other(
                                "live".to_string(),
                            ),
                            target_relays,
                            std::collections::HashMap::new(),
                        )
                        .await;
                        message_input.set(String::new());
                        reply_to.set(None);
                        if !messages.peek().iter().any(|e| e.id == event.id) {
                            let mut msgs = messages.write();
                            msgs.push(event);
                            if msgs.len() > MAX_CHAT_EVENTS {
                                let excess = msgs.len() - MAX_CHAT_EVENTS;
                                msgs.drain(0..excess);
                            }
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to sign live chat message: {e}");
                    }
                }
                sending.set(false);
            });
        }
    };

    // Pinned message lookup from stream metadata
    let pinned_event: Option<Event> = stream_meta.as_ref().and_then(|meta| {
        let first_pinned = meta.pinned.first()?;
        let target_id = EventId::from_hex(first_pinned).ok()?;
        messages.read().iter().find(|m| m.id == target_id).cloned()
    });

    // Apply viewer-side filter chips (All / Zaps / Following)
    let active_mode = *filter_mode.read();
    let all_msgs = messages.read().clone();
    let filtered_msgs: Vec<Event> = all_msgs
        .iter()
        .filter(|ev| match active_mode {
            ChatFilterMode::All => true,
            ChatFilterMode::Zaps => ev.kind == Kind::ZapReceipt,
            ChatFilterMode::Following => {
                if ev.kind == Kind::ZapReceipt {
                    return true;
                }
                let pk = ev.pubkey.to_hex();
                nostr_client::is_following_cached(&pk)
                    || crate::stores::auth_store::get_pubkey()
                        .as_deref()
                        .is_some_and(|me| me.eq_ignore_ascii_case(&pk))
                    || stream_meta
                        .as_ref()
                        .and_then(|m| m.role_for_pubkey(&pk))
                        .is_some_and(|r| r.is_privileged())
            }
        })
        .cloned()
        .collect();

    let render_chat_body = |container_id: String, in_sheet: bool| {
        let ephemeral_for_keydown = ephemeral_relays.read().clone();
        let ephemeral_for_click = ephemeral_for_keydown.clone();
        let jump_id = container_id.clone();
        let perform_send_keydown = perform_send.clone();
        let perform_send_click = perform_send.clone();
        let allowed_render = allowed_recipients.clone();
        let a_tag_render = a_tag.clone();

        rsx! {
            div { class: "flex-1 min-h-0 flex flex-col bg-background",
                // Header + Filter Pills
                div { class: "shrink-0 px-3.5 py-2.5 border-b border-border space-y-2",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            h3 { class: "font-bold text-sm sm:text-base", "Live Chat" }
                            if !all_msgs.is_empty() {
                                span { class: "text-[11px] text-muted-foreground tabular-nums",
                                    "{all_msgs.len()}"
                                }
                            }
                        }
                        div { class: "flex items-center gap-1",
                            for (mode, label) in [
                                (ChatFilterMode::All, "All"),
                                (ChatFilterMode::Zaps, "⚡ Zaps"),
                                (ChatFilterMode::Following, "Following"),
                            ] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if active_mode == mode {
                                        "px-2 py-0.5 rounded-full bg-primary text-primary-foreground text-[11px] font-semibold"
                                    } else {
                                        "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium text-muted-foreground transition"
                                    },
                                    onclick: move |_| filter_mode.set(mode),
                                    "{label}"
                                }
                            }
                            if !in_sheet {
                                button {
                                    r#type: "button",
                                    class: "lg:hidden p-1.5 hover:bg-accent rounded-lg transition ml-1",
                                    aria_label: "Expand chat",
                                    onclick: move |_| expanded.set(true),
                                    MaximizeIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }

                    // Pinned message banner
                    if let Some(ref pinned) = pinned_event {
                        div { class: "px-2.5 py-1.5 rounded-lg bg-primary/10 border border-primary/25 text-xs flex items-start gap-2",
                            span { class: "shrink-0", "📌" }
                            div { class: "min-w-0 flex-1 line-clamp-2 text-foreground/90",
                                "{pinned.content}"
                            }
                        }
                    }
                }

                // Messages List
                div { class: "relative flex-1 min-h-0 flex flex-col",
                    div {
                        id: "{container_id}",
                        class: "flex-1 overflow-y-auto px-3.5 py-3 space-y-2.5 scrollbar-minimal",
                        if *loading.read() {
                            div { class: "flex items-center justify-center h-full text-sm text-muted-foreground",
                                "Loading chat..."
                            }
                        } else if filtered_msgs.is_empty() {
                            div { class: "flex items-center justify-center h-full text-sm text-muted-foreground text-center px-4",
                                div {
                                    if active_mode == ChatFilterMode::Zaps {
                                        "No verified zaps in chat yet."
                                    } else if active_mode == ChatFilterMode::Following {
                                        "No messages from people you follow yet."
                                    } else {
                                        "No messages yet."
                                        br {}
                                        "Be the first to say hello!"
                                    }
                                }
                            }
                        } else {
                            for message in filtered_msgs.iter() {
                                if message.kind == Kind::ZapReceipt {
                                    ChatZapCard {
                                        key: "{message.id}",
                                        event: message.clone(),
                                        stream_coord: a_tag_render.clone(),
                                        allowed_recipients: allowed_render.clone(),
                                    }
                                } else if message.kind.as_u16() == KIND_LIVE_RAID {
                                    LiveRaidCard {
                                        key: "{message.id}",
                                        event: message.clone(),
                                        compact: true,
                                    }
                                } else if message.kind.as_u16() == KIND_LIVE_CLIP {
                                    LiveClipCard {
                                        key: "{message.id}",
                                        event: message.clone(),
                                        compact: true,
                                    }
                                } else {
                                    {
                                        let role = stream_meta
                                            .as_ref()
                                            .and_then(|m| m.role_for_pubkey(&message.pubkey.to_hex()));
                                        let reply_parent_id = message.tags.iter().find_map(|t| {
                                            let s = t.as_slice();
                                            if s.first().map(|v| v.as_str()) == Some("e") {
                                                s.get(1).cloned()
                                            } else {
                                                None
                                            }
                                        });
                                        let parent_snippet = reply_parent_id.as_deref().and_then(|pid| {
                                            all_msgs
                                                .iter()
                                                .find(|m| m.id.to_hex() == pid)
                                                .map(|m| m.content.chars().take(64).collect::<String>())
                                        });
                                        let msg_for_reply = message.clone();
                                        rsx! {
                                            ChatMessage {
                                                key: "{message.id}",
                                                event: message.clone(),
                                                role,
                                                parent_snippet,
                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                cached_muted_words: cached_muted_words.read().clone(),
                                                on_reply: move |_| reply_to.set(Some(msg_for_reply.clone())),
                                                on_pin: on_pin_message,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Scroll-paused pill ("New messages below")
                    if *scroll_paused.read() && *unread_while_paused.read() > 0 {
                        button {
                            r#type: "button",
                            class: "absolute bottom-3 left-1/2 -translate-x-1/2 px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold shadow-lg hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                let id = jump_id.clone();
                                scroll_paused.set(false);
                                unread_while_paused.set(0);
                                spawn(async move {
                                    js_scroll_to_bottom(&id).await;
                                });
                            },
                            "{unread_while_paused.read()} new messages ↓"
                        }
                    }
                }

                // Composer Footer
                if *has_signer.read() {
                    div { class: "shrink-0 p-3 border-t border-border space-y-2",
                        if let Some(ref target) = *reply_to.read() {
                            div { class: "flex items-center justify-between gap-2 px-2.5 py-1 rounded-lg bg-muted/70 text-xs",
                                span { class: "truncate text-muted-foreground",
                                    "Replying to: \"{target.content.chars().take(50).collect::<String>()}\""
                                }
                                button {
                                    r#type: "button",
                                    class: "p-0.5 hover:bg-accent rounded shrink-0",
                                    aria_label: "Cancel reply",
                                    onclick: move |_| reply_to.set(None),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                        div { class: "flex items-center gap-1.5",
                            EmojiPicker {
                                icon_only: true,
                                on_emoji_selected: move |selection: EmojiSelection| {
                                    let current = message_input.read().clone();
                                    message_input.set(format!("{}{}", current, selection.insertion_text()));
                                },
                            }
                            if let Some(ref on_zap) = on_quick_zap {
                                {
                                    let on_zap = *on_zap;
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "p-2 rounded-lg hover:bg-accent text-amber-500 transition shrink-0",
                                            title: "Send Zap Superchat",
                                            onclick: move |_| on_zap.call(()),
                                            ZapIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }
                            input {
                                r#type: "text",
                                class: "flex-1 min-w-0 px-3 py-2 text-sm bg-input border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                placeholder: "Send a message...",
                                value: "{message_input.read()}",
                                disabled: *sending.read(),
                                oninput: move |e| message_input.set(e.value()),
                                onkeydown: move |e| {
                                    if e.key() == Key::Enter && !e.modifiers().shift() {
                                        e.prevent_default();
                                        let content = message_input.read().clone();
                                        if content.trim().is_empty() || *sending.read() || !*has_signer.read() {
                                            return;
                                        }
                                        sending.set(true);
                                        perform_send_keydown(
                                            content,
                                            ephemeral_for_keydown.clone(),
                                            reply_to.peek().clone(),
                                        );
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold rounded-lg transition disabled:opacity-50 disabled:cursor-not-allowed shrink-0",
                                disabled: *sending.read() || message_input.read().trim().is_empty(),
                                onclick: move |_| {
                                    let content = message_input.read().clone();
                                    if content.trim().is_empty() || *sending.read() || !*has_signer.read() {
                                        return;
                                    }
                                    sending.set(true);
                                    perform_send_click(
                                        content,
                                        ephemeral_for_click.clone(),
                                        reply_to.peek().clone(),
                                    );
                                },
                                if *sending.read() { "..." } else { "Send" }
                            }
                        }
                    }
                } else {
                    div { class: "p-3 border-t border-border text-center text-xs text-muted-foreground",
                        "Sign in to join the chat"
                    }
                }
            }
        }
    };

    rsx! {
        div { class: "flex-1 min-h-0 flex flex-col bg-background",
            {render_chat_body(chat_container_id.clone(), false)}
        }

        // Standard Sheet drawer for mobile expanded chat (no raw fixed inset-0 overlay)
        if *expanded.read() {
            Sheet {
                open: true,
                on_open_change: move |open: bool| {
                    if !open {
                        expanded.set(false);
                    }
                },
                SheetContent {
                    side: SheetSide::Bottom,
                    class: Some("h-[88dvh] p-0 flex flex-col overflow-hidden".to_string()),
                    SheetTitle { class: "sr-only".to_string(), "Live Chat" }
                    {render_chat_body(format!("{chat_container_id}-sheet"), true)}
                }
            }
        }
    }
}

/// Verified Kind-9735 Zap Superchat card rendered inline in LiveChat.
#[component]
fn ChatZapCard(
    event: Event,
    stream_coord: String,
    allowed_recipients: Vec<PublicKey>,
) -> Element {
    let verified = engagement_port().and_then(|p| {
        p.verified_zap_with_comment_for_coordinate(
            &event,
            Some(&stream_coord),
            Some(&allowed_recipients),
        )
    });
    let sender_hex = verified
        .as_ref()
        .and_then(|(zap, _)| zap.sender.map(|pk| pk.to_hex()));
    let sender_meta = use_author_metadata(sender_hex.clone().unwrap_or_default());

    let Some((zap, _)) = verified else {
        return rsx! {};
    };
    let comment = zap.comment;
    let sats = zap.amount_sats;
    let sender_name = match sender_hex.as_deref() {
        Some(pk) => sender_meta
            .read()
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(pk)),
        None => "Anonymous".to_string(),
    };
    let sender_pic = sender_hex.as_ref().and_then(|_| {
        sender_meta
            .read()
            .as_ref()
            .and_then(|m| m.picture.as_ref().map(|u| u.to_string()))
    });

    // Color-tiered superchat styling by sat amount
    let tier_class = if sats >= 50_000 {
        "bg-gradient-to-r from-amber-500/25 via-orange-500/25 to-rose-500/25 border-orange-500/50"
    } else if sats >= 5_000 {
        "bg-amber-500/20 border-amber-500/45"
    } else {
        "bg-amber-500/10 border-amber-500/30"
    };

    rsx! {
        div { class: "rounded-xl border px-3 py-2 space-y-1 {tier_class}",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    if let Some(ref pk) = sender_hex {
                        Link {
                            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(pk))),
                            class: "flex items-center gap-2 min-w-0",
                            UserAvatar {
                                picture: sender_pic,
                                name: sender_name.clone(),
                                class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            }
                            span { class: "font-semibold text-xs truncate hover:underline",
                                "{sender_name}"
                            }
                        }
                    } else {
                        span { class: "font-semibold text-xs", "⚡ {sender_name}" }
                    }
                }
                span { class: "px-2 py-0.5 rounded-full bg-amber-500 text-black text-xs font-extrabold shrink-0",
                    "⚡ {format_sats_compact(sats)} sats"
                }
            }
            if let Some(ref msg) = comment {
                p { class: "text-xs text-foreground whitespace-pre-wrap break-words",
                    "{msg}"
                }
            }
        }
    }
}

#[component]
fn ChatMessage(
    event: Event,
    #[props(default)] role: Option<LiveParticipantRole>,
    #[props(default)] parent_snippet: Option<String>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
    on_reply: EventHandler<()>,
    #[props(default)] on_pin: Option<EventHandler<String>>,
) -> Element {
    let author_pubkey = event.pubkey.to_hex();
    let mut is_author_blocked = use_signal(|| None::<bool>);
    let mut is_word_filtered = use_signal(|| None::<bool>);
    let mut show_hidden_anyway = use_signal(|| false);

    let author_pubkey_check = author_pubkey.clone();
    let content_for_word_filter = event.content.clone();
    let hashtags_for_word_filter: Vec<String> = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "t")
        .filter_map(|tag| tag.content().map(|s| s.to_string()))
        .collect();
    let my_pubkey_for_filter = crate::stores::auth_store::get_pubkey().unwrap_or_default();

    use_effect(use_reactive!(|(
        cached_blocked_users,
        cached_muted_words,
        author_pubkey_check,
    )| {
        let author_pubkey = author_pubkey_check.clone();
        if let Some(ref blocked_set) = cached_blocked_users
            && let Ok(blocked) = nostr_client::is_user_blocked_cached(&author_pubkey, blocked_set)
        {
            is_author_blocked.set(Some(blocked));
        }
        if let Some(ref words_set) = cached_muted_words {
            if author_pubkey != my_pubkey_for_filter
                && crate::utils::content_filter::contains_muted_word(
                    &content_for_word_filter,
                    &hashtags_for_word_filter,
                    words_set,
                )
            {
                is_word_filtered.set(Some(true));
            } else {
                is_word_filtered.set(Some(false));
            }
        }
        if cached_blocked_users.is_none() {
            spawn(async move {
                match nostr_client::is_user_blocked(author_pubkey).await {
                    Ok(blocked) => is_author_blocked.set(Some(blocked)),
                    Err(_) => is_author_blocked.set(Some(false)),
                }
            });
        }
    }));

    // O(1) tracked reactive profile lookup (fixes untracked profiles::get_profile bug)
    let metadata = use_author_metadata(author_pubkey.clone());
    let author_name = metadata
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_picture = metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));

    let is_hidden = (is_author_blocked.read().unwrap_or(false)
        || is_word_filtered.read().unwrap_or(false))
        && !*show_hidden_anyway.read();

    rsx! {
        if is_hidden {
            div { class: "flex items-center gap-2 py-1 text-xs",
                div { class: "flex-1 text-muted-foreground",
                    if is_author_blocked.read().unwrap_or(false) {
                        "Message from blocked user"
                    } else {
                        "Contains muted word"
                    }
                }
                button {
                    r#type: "button",
                    class: "text-primary hover:underline",
                    onclick: move |_| show_hidden_anyway.set(true),
                    "Show"
                }
            }
        } else {
            div { class: "group/msg flex gap-2.5 items-start",
                Link {
                    to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey))),
                    class: "shrink-0 mt-0.5",
                    UserAvatar {
                        picture: author_picture,
                        name: author_name.clone(),
                        class: "w-7 h-7 rounded-full".to_string(),
                    }
                }
                div { class: "flex-1 min-w-0",
                    if let Some(ref parent) = parent_snippet {
                        div { class: "text-[11px] text-muted-foreground border-l-2 border-primary/50 pl-2 mb-0.5 truncate",
                            "↩ {parent}"
                        }
                    }
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        Link {
                            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey))),
                            class: "font-semibold text-xs hover:underline truncate max-w-[150px]",
                            "{author_name}"
                        }
                        if let Some(ref r) = role {
                            match r {
                                LiveParticipantRole::Host | LiveParticipantRole::Owner => rsx! {
                                    span { class: "px-1.5 py-0.2 rounded bg-red-600/90 text-white text-[10px] font-bold uppercase",
                                        "{r.label()}"
                                    }
                                },
                                LiveParticipantRole::Moderator => rsx! {
                                    span { class: "px-1.5 py-0.2 rounded bg-emerald-600/90 text-white text-[10px] font-bold uppercase",
                                        "Mod"
                                    }
                                },
                                LiveParticipantRole::Speaker => rsx! {
                                    span { class: "px-1.5 py-0.2 rounded bg-blue-600/90 text-white text-[10px] font-bold uppercase",
                                        "Speaker"
                                    }
                                },
                                _ => rsx! {},
                            }
                        }
                        span { class: "text-[10px] text-muted-foreground",
                            "{crate::utils::time::format_time_ago(event.created_at.as_secs())}"
                        }
                        div { class: "ml-auto opacity-0 group-hover/msg:opacity-100 focus-within:opacity-100 transition-opacity flex items-center gap-1",
                            button {
                                r#type: "button",
                                class: "text-[10px] text-muted-foreground hover:text-foreground px-1",
                                title: "Reply",
                                onclick: move |_| on_reply.call(()),
                                "Reply"
                            }
                            if let Some(ref pin_cb) = on_pin {
                                {
                                    let pin_cb = *pin_cb;
                                    let pin_msg_id = event.id.to_hex();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "text-[10px] text-muted-foreground hover:text-foreground px-1",
                                            title: "Pin message",
                                            onclick: move |_| pin_cb.call(pin_msg_id.clone()),
                                            "📌"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "text-sm leading-snug break-words",
                        RichContent {
                            content: event.content.clone(),
                            tags: event.tags.to_vec(),
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct RoomIngestSink {
    on_verified_zap: Option<EventHandler<LiveZapContribution>>,
    on_raid_detected: Option<EventHandler<Event>>,
    on_clip_detected: Option<EventHandler<Event>>,
    messages: Signal<Vec<Event>>,
    scroll_paused: Signal<bool>,
    unread_while_paused: Signal<usize>,
}

fn ingest_room_event(
    event: &Event,
    stream_author_pubkey: &str,
    a_tag: &str,
    stream_meta: Option<&ParsedLiveStream>,
    allowed_recipients: &[PublicKey],
    mut sink: RoomIngestSink,
) {
    if event.kind == Kind::ZapReceipt {
        if let Some((zap, _)) = engagement_port().and_then(|p| {
            p.verified_zap_with_comment_for_coordinate(
                event,
                Some(a_tag),
                Some(allowed_recipients),
            )
        }) {
            if let Some(ref cb) = sink.on_verified_zap {
                cb.call(LiveZapContribution {
                    receipt_id: event.id.to_hex(),
                    sender_pubkey: zap.sender.map(|s| s.to_hex()),
                    sats: zap.amount_sats,
                });
            }
        } else {
            return;
        }
    } else if event.kind.as_u16() == KIND_LIVE_RAID {
        if !is_authorized_outgoing_raid(event, stream_author_pubkey, a_tag, stream_meta) {
            return;
        }
        if let Some(ref cb) = sink.on_raid_detected {
            cb.call(event.clone());
        }
    } else if event.kind.as_u16() == KIND_LIVE_CLIP {
        if let Some(ref cb) = sink.on_clip_detected {
            cb.call(event.clone());
        }
    } else {
        let pk = event.pubkey.to_hex();
        let trusted = crate::stores::auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&pk))
            || nostr_client::is_following_cached(&pk)
            || crate::stores::social::wot_store::is_known_or_trusted(&pk);
        if !matches!(
            crate::stores::social::content_policy::check_broadcast_spam(event, trusted),
            nostrblue_protocol::anti_spam::SpamVerdict::Clean
        ) {
            return;
        }
    }

    let already_exists = sink.messages.peek().iter().any(|e| e.id == event.id);
    if !already_exists {
        let mut msgs = sink.messages.write();
        let insert_at = msgs
            .iter()
            .position(|msg| msg.created_at > event.created_at)
            .unwrap_or(msgs.len());
        msgs.insert(insert_at, event.clone());
        if msgs.len() > MAX_CHAT_EVENTS {
            let excess = msgs.len() - MAX_CHAT_EVENTS;
            msgs.drain(0..excess);
        }
        if *sink.scroll_paused.peek() {
            let cur = *sink.unread_while_paused.peek();
            sink.unread_while_paused.set(cur.saturating_add(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr_sdk::prelude::{FinalizeEvent, Keys};
    use nostrblue_protocol::nips::nip53::{LiveStatus, LiveStreamParticipant};

    fn stream_meta_with_host(
        author_pk: &str,
        d_tag: &str,
        host_pk: Option<&str>,
        host_verified: bool,
    ) -> ParsedLiveStream {
        let mut participants = Vec::new();
        if let Some(h) = host_pk {
            participants.push(LiveStreamParticipant {
                pubkey: h.to_string(),
                relay_hint: None,
                role: LiveParticipantRole::Host,
                proof: None,
                is_verified: host_verified,
            });
        }
        ParsedLiveStream {
            event_id: "00".repeat(32),
            pubkey: author_pk.to_string(),
            d_tag: d_tag.to_string(),
            coordinate: format!("30311:{author_pk}:{d_tag}"),
            created_at: 1_700_000_000,
            title: Some("Test Stream".to_string()),
            summary: None,
            image: None,
            streaming_url: Some("https://stream.example.com/live.m3u8".to_string()),
            streaming_urls: vec!["https://stream.example.com/live.m3u8".to_string()],
            recording_url: None,
            recording_urls: Vec::new(),
            raw_status: LiveStatus::Live,
            current_participants: None,
            total_participants: None,
            starts: None,
            ends: None,
            tags: Vec::new(),
            relays: Vec::new(),
            pinned: Vec::new(),
            goal_event_id: None,
            content_warning: None,
            product_coords: Vec::new(),
            participants,
            host_pubkey: host_pk.map(str::to_string),
            host_verified,
            service_url: None,
        }
    }

    #[test]
    fn raid_authorization_accepts_only_authorized_outgoing_raids() {
        let stream_author = Keys::generate();
        let verified_host = Keys::generate();
        let unverified_host = Keys::generate();
        let attacker = Keys::generate();
        let target_stream = format!("30311:{}:target", Keys::generate().public_key().to_hex());

        let author_hex = stream_author.public_key().to_hex();
        let this_coord = format!("30311:{author_hex}:show1");
        let meta_verified = stream_meta_with_host(
            &author_hex,
            "show1",
            Some(&verified_host.public_key().to_hex()),
            true,
        );
        let meta_unverified = stream_meta_with_host(
            &author_hex,
            "show1",
            Some(&unverified_host.public_key().to_hex()),
            false,
        );

        let build_raid = |signer: &Keys, root_coord: &str, mention_coord: &str| {
            EventBuilder::new(Kind::Custom(KIND_LIVE_RAID), "Going to raid!")
                .tags(vec![
                    Tag::custom("a", [root_coord, "", "root"]),
                    Tag::custom("a", [mention_coord, "", "mention"]),
                ])
                .finalize(signer)
                .unwrap()
        };

        // 1. Stream author outgoing raid -> authorized.
        let author_raid = build_raid(&stream_author, &this_coord, &target_stream);
        assert!(is_authorized_outgoing_raid(
            &author_raid,
            &author_hex,
            &this_coord,
            Some(&meta_verified),
        ));

        // 2. Cryptographically verified Host participant outgoing raid -> authorized.
        let host_raid = build_raid(&verified_host, &this_coord, &target_stream);
        assert!(is_authorized_outgoing_raid(
            &host_raid,
            &author_hex,
            &this_coord,
            Some(&meta_verified),
        ));

        // 3. Unverified Host participant -> rejected.
        let unverified_raid = build_raid(&unverified_host, &this_coord, &target_stream);
        assert!(!is_authorized_outgoing_raid(
            &unverified_raid,
            &author_hex,
            &this_coord,
            Some(&meta_unverified),
        ));

        // 4. Random third-party attacker -> rejected.
        let spoof_raid = build_raid(&attacker, &this_coord, &target_stream);
        assert!(!is_authorized_outgoing_raid(
            &spoof_raid,
            &author_hex,
            &this_coord,
            Some(&meta_verified),
        ));

        // 5. Incoming raid (this stream is `mention`, other stream is `root`) -> rejected even if signed by author.
        let incoming_raid = build_raid(&stream_author, &target_stream, &this_coord);
        assert!(!is_authorized_outgoing_raid(
            &incoming_raid,
            &author_hex,
            &this_coord,
            Some(&meta_verified),
        ));

        // 6. Self-raid (root == mention == this stream) -> rejected.
        let self_raid = build_raid(&stream_author, &this_coord, &this_coord);
        assert!(!is_authorized_outgoing_raid(
            &self_raid,
            &author_hex,
            &this_coord,
            Some(&meta_verified),
        ));

        // 7. Unmarked `a` tags without explicit `"root"` -> rejected.
        let unmarked = EventBuilder::new(Kind::Custom(KIND_LIVE_RAID), "Unmarked")
            .tags(vec![
                Tag::custom("a", [this_coord.as_str()]),
                Tag::custom("a", [target_stream.as_str()]),
            ])
            .finalize(&stream_author)
            .unwrap();
        assert!(!is_authorized_outgoing_raid(
            &unmarked,
            &author_hex,
            &this_coord,
            Some(&meta_verified),
        ));
    }

    #[test]
    fn live_chat_sub_mode_falls_back_to_pool_when_explicit_stream_relays_fail() {
        // No explicit relays -> immediately subscribe on user pool.
        assert_eq!(
            resolve_live_chat_sub_mode(false, false, false),
            LiveChatSubMode::PoolFallback
        );
        // Explicit relays still connecting -> wait rather than churn pool.
        assert_eq!(
            resolve_live_chat_sub_mode(true, false, false),
            LiveChatSubMode::WaitingForStreamRelays
        );
        // Explicit relays connected -> target connected stream relays.
        assert_eq!(
            resolve_live_chat_sub_mode(true, true, true),
            LiveChatSubMode::TargetedStreamRelays
        );
        // Explicit relays settled with zero connections -> fall back to pool relays!
        assert_eq!(
            resolve_live_chat_sub_mode(true, true, false),
            LiveChatSubMode::PoolFallback
        );
    }
}
