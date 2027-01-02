//! Reusable NIP-28 Public Channel Chat Component.
//!
//! Powered by the shared `src/components/chat/` kit:
//! - Bottom-anchored chronological `ChatTimeline` with true scroll-up pagination
//! - `ChatMessageRow` with NIP-10 reply quotes, NIP-25 reactions, NIP-57 zaps,
//!   NIP-56 reports, and NIP-28 client-side moderation (`kind:43` hide / `kind:44` mute)
//! - `ChatComposerBar` with Blossom media uploads and NIP-30 custom emoji tags
//! - Zero raw `fixed inset-0` overlays and zero duplicate header/fetches when hosted in `ChatDetail`

use nostrblue_protocol::CompactSortExt;
use crate::components::chat::{
    format_chat_day_label, ChatComposerBar, ChatDateDivider, ChatMessageRow, ChatReactionChip,
    ChatReplyContext, ChatTimeline,
};
use crate::components::icons::{EyeOffIcon, VolumeXIcon};
use crate::hooks::{
    compute_chat_tail_window, use_mute_block_cache, use_relay_subscription_to, use_stale_guard,
    StaleGuard,
};
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, FetchProfile, HAS_SIGNER};
use crate::stores::profiles;
use crate::stores::social::channel_store::{
    cache_channel, cache_channel_metadata, channel_creation_by_id_filter,
    channel_messages_realtime_filter_since, channel_metadata_filter,
    channel_reactions_realtime_filter, compute_channel_target_relays, current_user_read_relays,
    decode_channel_id, extract_reply_target, fetch_channel_events_with_relays,
    fetch_channel_messages_page, fetch_channel_reactions, get_cached_channel,
    get_channel_effective_info_tracked, get_channel_relay_url, hide_channel_message,
    mute_channel_user, parse_channel_creation, parse_channel_metadata, parse_channel_reaction,
    send_channel_message, send_channel_reaction, Channel, HIDDEN_CHANNEL_MESSAGES,
    MUTED_CHANNEL_USERS,
};
use crate::stores::social::wot_store;
use crate::utils::{profile_prefetch, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Event, EventId, PublicKey, RelayUrl};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const MESSAGES_PAGE_SIZE: usize = 80;
const INITIAL_VISIBLE_MESSAGES: usize = 80;
const VISIBLE_MESSAGES_STEP: usize = 80;
const REACTION_SUB_CAP: usize = 150;

fn release_and_cleanup_chat_relays(relays: Vec<String>, task_name: &'static str) {
    if relays.is_empty() {
        return;
    }
    crate::stores::relay::room_relays::release_view_relays(&relays);
    crate::platform::spawn::spawn_forever_catch_unwind(task_name, async move {
        if let Some(client) = nostr_client::get_client() {
            crate::stores::relay::room_relays::cleanup_room_relays(&client, &relays).await;
        }
    });
}

async fn attach_and_retain_chat_relays(
    client: &nostr_sdk::client::Client,
    candidate_urls: &[String],
    guard: StaleGuard,
    stamp: u64,
    mut added_room_relays: Signal<Vec<String>>,
) {
    let capped = compute_channel_target_relays(candidate_urls, &[], &[]);
    if capped.is_empty() {
        return;
    }
    let membership = crate::stores::relay::ensure_room_relays(client, &capped).await;
    if membership.newly_added.is_empty() {
        return;
    }
    if guard.is_stale(stamp) || dioxus::core::Runtime::try_current().is_none() {
        crate::stores::relay::room_relays::cleanup_room_relays(client, &membership.newly_added)
            .await;
        return;
    }
    let Ok(mut tracked) = added_room_relays.try_write() else {
        crate::stores::relay::room_relays::cleanup_room_relays(client, &membership.newly_added)
            .await;
        return;
    };
    let mut newly_tracked = Vec::new();
    for url in membership.newly_added {
        if !tracked.contains(&url) {
            tracked.push(url.clone());
            newly_tracked.push(url);
        }
    }
    drop(tracked);
    if !newly_tracked.is_empty() {
        crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
    }
}

fn ingest_reaction_event(
    event: &Event,
    seen_reaction_ids: &mut Signal<HashSet<EventId>>,
    local_reactions: &mut Signal<HashMap<String, HashMap<String, Vec<String>>>>,
) {
    let Ok(mut seen) = seen_reaction_ids.try_write() else {
        return;
    };
    if !seen.insert(event.id) {
        return;
    }
    drop(seen);
    let Some((target_id, emoji, author_hex)) = parse_channel_reaction(event) else {
        return;
    };
    let Ok(mut map) = local_reactions.try_write() else {
        return;
    };
    let entry = map.entry(target_id).or_default();
    let authors = entry.entry(emoji).or_default();
    if !authors.iter().any(|a| a.eq_ignore_ascii_case(&author_hex)) {
        authors.push(author_hex);
    }
}

fn recent_message_ids_for_reactions(msgs: &[Event]) -> Vec<EventId> {
    let start = msgs.len().saturating_sub(REACTION_SUB_CAP);
    msgs[start..].iter().map(|e| e.id).collect()
}

/// Reusable NIP-28 channel chat stream.
#[component]
pub fn ChannelChat(
    /// Hex event ID (or `nevent1…`/`note1…`) of the `kind:40` channel creation event.
    channel_id: String,
    /// Render compact internal header when embedded standalone (set `false` inside `ChatDetail`).
    #[props(default = true)]
    show_header: bool,
    /// When true, restrict visible messages to Web-of-Trust authors (plus self & followed).
    #[props(default = false)]
    wot_only: bool,
    /// Optional prefetched channel from parent (`ChatDetail`) to avoid duplicate `kind:40`/`41` fetches.
    #[props(default)]
    prefetched_channel: Option<Channel>,
    /// Channel-scoped relay URLs (`nevent` hints + kind-40/41 declared relays).
    #[props(default)]
    channel_relays: Vec<String>,
) -> Element {
    let toast = consume_toast();
    let mut messages = use_signal(Vec::<Event>::new);
    let mut loading = use_signal(|| true);
    let mut loading_older = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_ts = use_signal(|| None::<u64>);
    let mut draft = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let mut reply_target = use_signal(|| None::<Event>);
    let mut local_reactions = use_signal(HashMap::<String, HashMap<String, Vec<String>>>::new);
    let mut seen_reaction_ids = use_signal(HashSet::<EventId>::new);
    let mut reaction_sub_ids = use_signal(Vec::<EventId>::new);
    let mut channel_info: Signal<Option<Channel>> = use_signal(|| prefetched_channel.clone());
    let mut relay_url_for_send: Signal<Option<RelayUrl>> = use_signal(|| None);
    let mut added_room_relays: Signal<Vec<String>> = use_signal(Vec::new);
    let mut active_channel_relays: Signal<Vec<String>> =
        use_signal(|| compute_channel_target_relays(&channel_relays, &[], &[]));
    let mut loaded_channel_key: Signal<String> = use_signal(String::new);
    let mut visible_msg_limit = use_signal(|| INITIAL_VISIBLE_MESSAGES);
    let mut had_prefetched = use_signal(|| prefetched_channel.is_some());

    let has_signer = *HAS_SIGNER.read();
    let (_, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let load_guard = use_stale_guard();
    let reaction_debounce_guard = use_stale_guard();

    use_drop(move || {
        let to_clean = added_room_relays
            .try_write()
            .ok()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_else(|| {
                added_room_relays
                    .try_peek()
                    .ok()
                    .map(|r| r.clone())
                    .unwrap_or_default()
            });
        release_and_cleanup_chat_relays(to_clean, "channel_chat_room_relays_cleanup");
    });

    // Sync prefetched channel updates from parent (including clearing on room switch)
    use_effect(use_reactive(&prefetched_channel, move |ch| {
        if ch.is_some() {
            had_prefetched.set(true);
            channel_info.set(ch);
        } else if *had_prefetched.peek() {
            channel_info.set(None);
        }
    }));

    let chat_container_id = format!(
        "channel-chat-timeline-{}",
        channel_id.chars().take(12).collect::<String>()
    );

    // Initial history fetch (plus channel info only if not prefetched).
    // Re-runs when `channel_id` changes (full reset) or when `channel_relays`
    // expands once kind:40/41 declared relays finish loading (incremental merge).
    let cid_for_load = channel_id.clone();
    let has_prefetched = prefetched_channel.is_some();
    let prop_relays_norm = compute_channel_target_relays(&channel_relays, &[], &[]);
    use_effect(use_reactive(
        (&cid_for_load, &prop_relays_norm),
        move |(cid, prop_relays)| {
            let stamp = load_guard.bump();
            let switched_channel = loaded_channel_key
                .try_peek()
                .ok()
                .is_none_or(|prev| prev.as_str() != cid.as_str());
            if switched_channel {
                let prev_relays = added_room_relays
                    .try_write()
                    .ok()
                    .map(|mut w| std::mem::take(&mut *w))
                    .unwrap_or_default();
                release_and_cleanup_chat_relays(prev_relays, "channel_chat_switch_relays_cleanup");
                loaded_channel_key.set(cid.clone());
                reaction_debounce_guard.bump();
                messages.write().clear();
                local_reactions.write().clear();
                seen_reaction_ids.write().clear();
                reaction_sub_ids.write().clear();
                draft.set(String::new());
                reply_target.set(None);
                let new_hex = decode_channel_id(&cid).ok().map(|(eid, _)| eid.to_hex());
                let keep_info = channel_info
                    .try_peek()
                    .ok()
                    .and_then(|c| c.as_ref().map(|ch| ch.id.clone()))
                    .zip(new_hex)
                    .is_some_and(|(cur, next)| cur.eq_ignore_ascii_case(&next));
                if !keep_info {
                    channel_info.set(None);
                }
                relay_url_for_send.set(None);
                oldest_ts.set(None);
                has_more.set(true);
                visible_msg_limit.set(INITIAL_VISIBLE_MESSAGES);
                loading.set(true);
                active_channel_relays.set(prop_relays.clone());
            }

            spawn(async move {
                let (event_id, relay_hints) = match decode_channel_id(&cid) {
                    Ok(v) => v,
                    Err(e) => {
                        log::error!("Failed to decode channel ID: {e}");
                        if !load_guard.is_stale(stamp) {
                            loading.set(false);
                        }
                        return;
                    }
                };

                let hint_strings: Vec<String> =
                    relay_hints.iter().map(|r| r.to_string()).collect();
                let mut target_channel_relays =
                    compute_channel_target_relays(&hint_strings, &prop_relays, &[]);

                if !target_channel_relays.is_empty()
                    && let Some(client) = nostr_client::get_client()
                {
                    attach_and_retain_chat_relays(
                        &client,
                        &target_channel_relays,
                        load_guard,
                        stamp,
                        added_room_relays,
                    )
                    .await;
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                }

                // Only fetch kind:40/41 here if parent didn't prefetch
                let info_missing = channel_info
                    .try_peek()
                    .ok()
                    .is_none_or(|c| c.is_none());
                if !has_prefetched && info_missing {
                    if let Some(cached) = get_cached_channel(&event_id.to_hex()) {
                        if !load_guard.is_stale(stamp) {
                            target_channel_relays = compute_channel_target_relays(
                                &target_channel_relays,
                                &cached.relays,
                                &[],
                            );
                            channel_info.set(Some(cached));
                        }
                    } else if let Ok(events) = fetch_channel_events_with_relays(
                        channel_creation_by_id_filter(event_id),
                        &target_channel_relays,
                        FetchProfile::Std,
                    )
                    .await
                        && !load_guard.is_stale(stamp)
                        && let Some(ev) = events.first()
                        && let Some(ch) = parse_channel_creation(ev)
                    {
                        target_channel_relays = compute_channel_target_relays(
                            &target_channel_relays,
                            &ch.relays,
                            &[],
                        );
                        cache_channel(ch.clone());
                        channel_info.set(Some(ch));
                    }

                    if !target_channel_relays.is_empty()
                        && let Some(client) = nostr_client::get_client()
                    {
                        attach_and_retain_chat_relays(
                            &client,
                            &target_channel_relays,
                            load_guard,
                            stamp,
                            added_room_relays,
                        )
                        .await;
                        if load_guard.is_stale(stamp) {
                            return;
                        }
                    }

                    let ch_pk_opt = channel_info
                        .try_peek()
                        .ok()
                        .and_then(|c| c.as_ref().map(|ch| ch.pubkey.clone()));
                    if let Some(ch_pk) = ch_pk_opt
                        && let Ok(events) = fetch_channel_events_with_relays(
                            channel_metadata_filter(event_id),
                            &target_channel_relays,
                            FetchProfile::Ui,
                        )
                        .await
                        && !load_guard.is_stale(stamp)
                        && let Some(meta) = events
                            .iter()
                            .filter_map(|e| parse_channel_metadata(e, &ch_pk))
                            .max_by_key(|m| m.updated_at)
                    {
                        let meta_relays = meta.relays.clone();
                        cache_channel_metadata(meta);
                        if !meta_relays.is_empty() {
                            target_channel_relays = compute_channel_target_relays(
                                &target_channel_relays,
                                &meta_relays,
                                &[],
                            );
                            if let Some(client) = nostr_client::get_client() {
                                attach_and_retain_chat_relays(
                                    &client,
                                    &meta_relays,
                                    load_guard,
                                    stamp,
                                    added_room_relays,
                                )
                                .await;
                                if load_guard.is_stale(stamp) {
                                    return;
                                }
                            }
                        }
                    }
                }

                if load_guard.is_stale(stamp) {
                    return;
                }
                if active_channel_relays
                    .try_peek()
                    .ok()
                    .is_none_or(|cur| *cur != target_channel_relays)
                {
                    active_channel_relays.set(target_channel_relays.clone());
                }

                let relay = get_channel_relay_url(&relay_hints, &target_channel_relays).await;
                if load_guard.is_stale(stamp) {
                    return;
                }
                relay_url_for_send.set(Some(relay));

                match fetch_channel_messages_page(
                    event_id,
                    MESSAGES_PAGE_SIZE,
                    None,
                    &target_channel_relays,
                )
                .await
                {
                    Ok(page) => {
                        if load_guard.is_stale(stamp) {
                            return;
                        }
                        // Compute pagination cursor and has_more from the raw relay page
                        // BEFORE broadcast spam filtering so spam bursts never stall paging.
                        let raw_count = page.len();
                        let raw_oldest_ts = page.iter().map(|e| e.created_at.as_secs()).min();
                        let cleaned = filter_broadcast_spam(page);
                        let (pubkeys, msg_ids, sub_ids) = if switched_channel {
                            has_more.set(raw_count > 0 && raw_oldest_ts.is_some_and(|t| t > 1));
                            oldest_ts.set(raw_oldest_ts);
                            let pks: Vec<PublicKey> =
                                cleaned.iter().map(|e| e.pubkey).collect();
                            let mids: Vec<EventId> = cleaned.iter().map(|e| e.id).collect();
                            let sids = recent_message_ids_for_reactions(&cleaned);
                            messages.set(cleaned);
                            (pks, mids, sids)
                        } else {
                            let existing: HashSet<EventId> = messages
                                .try_peek()
                                .ok()
                                .map(|m| m.iter().map(|e| e.id).collect())
                                .unwrap_or_default();
                            let fresh: Vec<Event> = cleaned
                                .into_iter()
                                .filter(|e| !existing.contains(&e.id))
                                .collect();
                            let pks: Vec<PublicKey> = fresh.iter().map(|e| e.pubkey).collect();
                            let mids: Vec<EventId> = fresh.iter().map(|e| e.id).collect();
                            let merged_oldest = match (*oldest_ts.peek(), raw_oldest_ts) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (a, b) => a.or(b),
                            };
                            oldest_ts.set(merged_oldest);
                            if raw_count > 0 && raw_oldest_ts.is_some_and(|t| t > 1) {
                                has_more.set(true);
                            }
                            if !fresh.is_empty()
                                && let Ok(mut cur) = messages.try_write()
                            {
                                cur.extend(fresh);
                                cur.sort_compact_by_key(|e| (e.created_at, e.id));
                                let sids = recent_message_ids_for_reactions(&cur);
                                drop(cur);
                                (pks, mids, sids)
                            } else {
                                let sids = messages
                                    .try_peek()
                                    .ok()
                                    .map(|m| recent_message_ids_for_reactions(&m))
                                    .unwrap_or_default();
                                (pks, mids, sids)
                            }
                        };
                        if reaction_sub_ids
                            .try_peek()
                            .ok()
                            .is_none_or(|cur| *cur != sub_ids)
                        {
                            reaction_sub_ids.set(sub_ids);
                        }
                        loading.set(false);
                        if !msg_ids.is_empty() {
                            let rx_relays = target_channel_relays.clone();
                            spawn(async move {
                                if let Ok(rx_events) =
                                    fetch_channel_reactions(&msg_ids, &rx_relays).await
                                    && !load_guard.is_stale(stamp)
                                {
                                    for rx in &rx_events {
                                        ingest_reaction_event(
                                            rx,
                                            &mut seen_reaction_ids,
                                            &mut local_reactions,
                                        );
                                    }
                                }
                            });
                        }
                        if !pubkeys.is_empty() {
                            profile_prefetch::prefetch_pubkeys(pubkeys).await;
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to fetch channel messages: {e}");
                        if !load_guard.is_stale(stamp) {
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    // Live subscription for incoming kind:42 messages and kind:7 reactions,
    // explicitly targeting BOTH channel-declared / nevent-hint relays AND user READ relays.
    {
        let decoded_channel_id = decode_channel_id(&channel_id).ok().map(|(eid, _)| eid);
        let since = crate::hooks::use_pinned_since(decoded_channel_id);
        let realtime_filter =
            decoded_channel_id.map(|eid| channel_messages_realtime_filter_since(eid, since));
        let user_read_relays = current_user_read_relays();
        let subscription_relays = compute_channel_target_relays(
            &active_channel_relays.read(),
            &[],
            &user_read_relays,
        );
        use_relay_subscription_to(
            realtime_filter,
            None,
            subscription_relays.clone(),
            move |event: &Event| {
                if !is_clean_chat_event(event) {
                    return;
                }
                let already_exists = messages
                    .try_peek()
                    .ok()
                    .is_some_and(|m| m.iter().any(|e| e.id == event.id));
                if !already_exists {
                    let Ok(mut msgs) = messages.try_write() else {
                        return;
                    };
                    let pos = msgs
                        .iter()
                        .position(|m| m.created_at > event.created_at)
                        .unwrap_or(msgs.len());
                    msgs.insert(pos, event.clone());
                    drop(msgs);
                    let pk = event.pubkey;
                    spawn(async move {
                        profile_prefetch::prefetch_pubkeys(vec![pk]).await;
                    });
                    // Debounce updating the kind:7 reaction subscription ID list so
                    // bursty rooms never churn subscriptions on every message.
                    let d_stamp = reaction_debounce_guard.bump();
                    spawn(async move {
                        crate::platform::timer::sleep_ms(3000).await;
                        if reaction_debounce_guard.is_stale(d_stamp) {
                            return;
                        }
                        let Some(next_ids) = messages
                            .try_peek()
                            .ok()
                            .map(|m| recent_message_ids_for_reactions(&m))
                        else {
                            return;
                        };
                        if reaction_sub_ids
                            .try_peek()
                            .ok()
                            .is_none_or(|cur| *cur != next_ids)
                        {
                            reaction_sub_ids.set(next_ids);
                        }
                    });
                }
            },
        );

        // Live NIP-25 kind:7 reactions subscription for the newest 150 messages
        let rx_since = crate::hooks::use_pinned_since(decoded_channel_id);
        let rx_filter =
            channel_reactions_realtime_filter(reaction_sub_ids.read().clone(), rx_since);
        use_relay_subscription_to(
            rx_filter,
            None,
            subscription_relays,
            move |event: &Event| {
                ingest_reaction_event(event, &mut seen_reaction_ids, &mut local_reactions);
            },
        );
    }

    // Load older messages handler (true scroll-up pagination beyond 200 messages)
    let cid_for_older = channel_id.clone();
    let handle_load_older = use_callback(move |_: ()| {
        if *loading_older.peek() || !*has_more.peek() {
            return;
        }
        let Some(until_sec) = *oldest_ts.peek() else {
            has_more.set(false);
            return;
        };
        if until_sec <= 1 {
            has_more.set(false);
            return;
        }
        let Ok((event_id, _)) = decode_channel_id(&cid_for_older) else {
            return;
        };
        let stamp = load_guard.current();
        let target_relays = active_channel_relays
            .try_peek()
            .ok()
            .map(|r| r.clone())
            .unwrap_or_default();
        loading_older.set(true);
        spawn(async move {
            match fetch_channel_messages_page(
                event_id,
                MESSAGES_PAGE_SIZE,
                Some(until_sec.saturating_sub(1)),
                &target_relays,
            )
            .await
            {
                Ok(older) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    // Advance cursor and has_more from the raw relay page BEFORE spam filtering
                    // so spam-heavy history pages never strand pagination.
                    let raw_count = older.len();
                    let raw_oldest_ts = older.iter().map(|e| e.created_at.as_secs()).min();
                    if raw_count == 0 {
                        has_more.set(false);
                    } else {
                        match raw_oldest_ts {
                            Some(next_ts) if next_ts < until_sec && next_ts > 1 => {
                                oldest_ts.set(Some(next_ts));
                            }
                            Some(next_ts) => {
                                oldest_ts.set(Some(next_ts));
                                has_more.set(false);
                            }
                            None => {
                                has_more.set(false);
                            }
                        }
                        let cleaned = filter_broadcast_spam(older);
                        let existing: HashSet<EventId> = messages
                            .try_peek()
                            .ok()
                            .map(|m| m.iter().map(|e| e.id).collect())
                            .unwrap_or_default();
                        let fresh: Vec<Event> = cleaned
                            .into_iter()
                            .filter(|e| !existing.contains(&e.id))
                            .collect();
                        if !fresh.is_empty() {
                            let pubkeys: Vec<PublicKey> = fresh.iter().map(|e| e.pubkey).collect();
                            let older_ids: Vec<EventId> = fresh.iter().map(|e| e.id).collect();
                            if let Ok(mut current) = messages.try_write() {
                                let mut merged = fresh;
                                merged.append(&mut *current);
                                merged.sort_compact_by_key(|e| (e.created_at, e.id));
                                *current = merged;
                            }
                            let rx_relays = target_relays.clone();
                            spawn(async move {
                                if let Ok(rx_events) =
                                    fetch_channel_reactions(&older_ids, &rx_relays).await
                                    && !load_guard.is_stale(stamp)
                                {
                                    for rx in &rx_events {
                                        ingest_reaction_event(
                                            rx,
                                            &mut seen_reaction_ids,
                                            &mut local_reactions,
                                        );
                                    }
                                }
                            });
                            profile_prefetch::prefetch_pubkeys(pubkeys).await;
                        }
                    }
                }
                Err(e) => log::warn!("Failed to load older channel messages: {e}"),
            }
            if !load_guard.is_stale(stamp) {
                loading_older.set(false);
            }
        });
    });

    // Send message handler
    let cid_for_send = channel_id.clone();
    let handle_send = use_callback(move |content: String| {
        if *sending.peek() || !*HAS_SIGNER.peek() {
            return;
        }
        let cid = cid_for_send.clone();
        let reply_ev = reply_target.peek().clone();
        let target_relays = active_channel_relays
            .try_peek()
            .ok()
            .map(|r| r.clone())
            .unwrap_or_default();
        let toast_c = toast;
        sending.set(true);
        spawn(async move {
            let (event_id, relay_hints) = match decode_channel_id(&cid) {
                Ok(v) => v,
                Err(e) => {
                    sending.set(false);
                    toast_c.error(e, ToastOptions::new().duration(Duration::from_secs(3)));
                    return;
                }
            };
            let relay = match relay_url_for_send.try_peek().ok().and_then(|r| r.clone()) {
                Some(r) => r,
                None => get_channel_relay_url(&relay_hints, &target_relays).await,
            };
            let reply_pair = reply_ev.map(|ev| (ev.id, ev.pubkey));
            match send_channel_message(event_id, relay, &content, reply_pair, &target_relays).await
            {
                Ok(event) => {
                    draft.set(String::new());
                    reply_target.set(None);
                    let exists = messages
                        .try_peek()
                        .ok()
                        .is_some_and(|m| m.iter().any(|e| e.id == event.id));
                    if !exists
                        && let Ok(mut msgs) = messages.try_write()
                    {
                        msgs.push(event);
                    }
                }
                Err(e) => {
                    toast_c.error(
                        format!("Send failed: {e}"),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                }
            }
            sending.set(false);
        });
    });

    // Quick reaction handler with optimistic rollback on publish failure
    let handle_react = use_callback(move |(msg_ev, emoji): (Event, String)| {
        let my_pk = auth_store::get_pubkey()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let eid = msg_ev.id.to_hex();
        let target_relays = active_channel_relays
            .try_peek()
            .ok()
            .map(|r| r.clone())
            .unwrap_or_default();
        let toast_c = toast;
        // Optimistic update
        let added = {
            let mut map = local_reactions.write();
            let entry = map.entry(eid.clone()).or_default();
            let authors = entry.entry(emoji.clone()).or_default();
            if !my_pk.is_empty() && !authors.iter().any(|a| a.eq_ignore_ascii_case(&my_pk)) {
                authors.push(my_pk.clone());
                true
            } else {
                false
            }
        };
        spawn(async move {
            if let Err(e) = send_channel_reaction(&msg_ev, &emoji, &target_relays).await {
                if added
                    && let Ok(mut map) = local_reactions.try_write()
                    && let Some(entry) = map.get_mut(&eid)
                {
                    if let Some(authors) = entry.get_mut(&emoji) {
                        authors.retain(|a| !a.eq_ignore_ascii_case(&my_pk));
                        if authors.is_empty() {
                            entry.remove(&emoji);
                        }
                    }
                    if entry.is_empty() {
                        map.remove(&eid);
                    }
                }
                toast_c.error(e, ToastOptions::new().duration(Duration::from_secs(3)));
            }
        });
    });

    // Apply client-side filters (blocked users, muted words, kind:43 hidden, kind:44 muted, WoT)
    let hidden_msgs = HIDDEN_CHANNEL_MESSAGES.read();
    let muted_users = MUTED_CHANNEL_USERS.read();
    let blocked_set = cached_blocked_users.read();
    let muted_words_set = cached_muted_words.read();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    let channel_hex_norm = decode_channel_id(&channel_id)
        .map(|(eid, _)| eid.to_hex())
        .unwrap_or_else(|_| channel_id.clone());

    let all_msgs = messages.read();
    let msg_lookup: HashMap<String, &Event> =
        all_msgs.iter().map(|e| (e.id.to_hex(), e)).collect();

    let visible_messages: Vec<Event> = all_msgs
        .iter()
        .filter(|ev| {
            let eid = ev.id.to_hex().to_ascii_lowercase();
            let pk = ev.pubkey.to_hex().to_ascii_lowercase();
            if hidden_msgs.contains(&eid) || muted_users.contains(&pk) {
                return false;
            }
            if let Some(ref blocked) = *blocked_set
                && nostr_client::is_user_blocked_cached(&pk, blocked).unwrap_or(false)
            {
                return false;
            }
            if !pk.eq_ignore_ascii_case(&my_pk)
                && let Some(ref words) = *muted_words_set
                && crate::utils::content_filter::contains_muted_word(&ev.content, &[], words)
            {
                return false;
            }
            !(wot_only
                && !pk.eq_ignore_ascii_case(&my_pk)
                && !nostr_client::is_following_cached(&pk)
                && !wot_store::is_known_or_trusted(&pk))
        })
        .cloned()
        .collect();

    let reply_banner = reply_target.read().as_ref().map(|ev| {
        let pk = ev.pubkey.to_hex();
        let author = profiles::get_profile(&pk)
            .and_then(|m| profiles::display_name_or_name(&m))
            .unwrap_or_else(|| truncate_pubkey(&pk));
        let snippet: String = ev.content.chars().take(90).collect();
        (author, snippet)
    });

    let header_title = channel_info
        .read()
        .as_ref()
        .and_then(|ch| get_channel_effective_info_tracked(ch).name)
        .unwrap_or_else(|| "Public Chat".to_string());

    let rx_map = local_reactions.read();
    let (visible_range, hidden_earlier) =
        compute_chat_tail_window(visible_messages.len(), *visible_msg_limit.read());
    let windowed_messages = &visible_messages[visible_range.clone()];
    let timeline_has_more = hidden_earlier > 0 || *has_more.read();
    let tail_key = visible_messages.last().map(|m| m.id.to_hex());

    rsx! {
        div { class: "flex-1 min-h-0 flex flex-col bg-background",
            if show_header {
                div { class: "shrink-0 px-4 py-2.5 border-b border-border/70 flex items-center justify-between",
                    h3 { class: "font-semibold text-sm truncate", "{header_title}" }
                }
            }

            ChatTimeline {
                container_id: chat_container_id,
                room_key: channel_id.clone(),
                message_count: windowed_messages.len(),
                tail_key,
                loading: *loading.read(),
                has_more: timeline_has_more,
                loading_more: *loading_older.read(),
                on_load_older: move |_: ()| {
                    if hidden_earlier > 0 {
                        let next = visible_msg_limit.peek().saturating_add(VISIBLE_MESSAGES_STEP);
                        visible_msg_limit.set(next);
                    } else {
                        let next = visible_msg_limit.peek().saturating_add(MESSAGES_PAGE_SIZE);
                        visible_msg_limit.set(next);
                        handle_load_older.call(());
                    }
                },
                empty_title: if wot_only {
                    "No messages from your Web of Trust".to_string()
                } else {
                    "No messages yet".to_string()
                },
                empty_subtitle: if wot_only {
                    "Disable the WoT filter in the header to view all room messages.".to_string()
                } else {
                    "Say hello and start the conversation.".to_string()
                },
                for (offset, msg) in windowed_messages.iter().enumerate() {
                    {
                        let idx = visible_range.start + offset;
                        let cur_day = msg.created_at.as_secs() / 86_400;
                        let prev_day = idx
                            .checked_sub(1)
                            .and_then(|i| visible_messages.get(i))
                            .map(|m| m.created_at.as_secs() / 86_400);
                        let show_day = prev_day != Some(cur_day);
                        let day_label = if show_day {
                            Some(format_chat_day_label(msg.created_at.as_secs()))
                        } else {
                            None
                        };

                        let reply_ctx = extract_reply_target(msg, &channel_hex_norm).and_then(|tid| {
                            msg_lookup.get(&tid).map(|orig| {
                                let opk = orig.pubkey.to_hex();
                                let aname = profiles::get_profile(&opk)
                                    .and_then(|m| profiles::display_name_or_name(&m))
                                    .unwrap_or_else(|| truncate_pubkey(&opk));
                                ChatReplyContext {
                                    event_id: tid,
                                    author_name: aname,
                                    snippet: orig.content.chars().take(120).collect(),
                                }
                            })
                        });

                        let eid_hex = msg.id.to_hex();
                        let author_hex = msg.pubkey.to_hex();
                        let chips: Vec<ChatReactionChip> = rx_map
                            .get(&eid_hex)
                            .map(|m| {
                                let mut list: Vec<ChatReactionChip> = m
                                    .iter()
                                    .filter_map(|(em, authors)| {
                                        let visible_authors: Vec<&String> = authors
                                            .iter()
                                            .filter(|pk| {
                                                let pk_low = pk.to_ascii_lowercase();
                                                if muted_users.contains(&pk_low) {
                                                    return false;
                                                }
                                                if let Some(ref blocked) = *blocked_set
                                                    && nostr_client::is_user_blocked_cached(
                                                        &pk_low, blocked,
                                                    )
                                                    .unwrap_or(false)
                                                {
                                                    return false;
                                                }
                                                true
                                            })
                                            .collect();
                                        if visible_authors.is_empty() {
                                            return None;
                                        }
                                        Some(ChatReactionChip {
                                            emoji: em.clone(),
                                            count: visible_authors.len(),
                                            reacted_by_me: !my_pk.is_empty()
                                                && visible_authors
                                                    .iter()
                                                    .any(|a| a.eq_ignore_ascii_case(&my_pk)),
                                        })
                                    })
                                    .collect();
                                list.sort_compact_by(|a, b| {
                                    b.count.cmp(&a.count).then_with(|| a.emoji.cmp(&b.emoji))
                                });
                                list
                            })
                            .unwrap_or_default();

                        let eid_for_hide = eid_hex.clone();
                        let pk_for_mute = author_hex.clone();
                        let is_own = !my_pk.is_empty() && author_hex.eq_ignore_ascii_case(&my_pk);

                        rsx! {
                            div { key: "{eid_hex}",
                                if let Some(label) = day_label {
                                    ChatDateDivider { label }
                                }
                                ChatMessageRow {
                                    event: msg.clone(),
                                    reply_context: reply_ctx,
                                    reactions: chips,
                                    show_wot_cue: true,
                                    on_reply: move |ev: Event| reply_target.set(Some(ev)),
                                    on_react: handle_react,
                                    extra_actions: if has_signer {
                                        Some(rsx! {
                                            button {
                                                r#type: "button",
                                                title: "Hide message (NIP-28)",
                                                aria_label: "Hide message",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                onclick: move |_| {
                                                    let id = eid_for_hide.clone();
                                                    let toast_c = toast;
                                                    spawn(async move {
                                                        match hide_channel_message(&id, None).await {
                                                            Ok(()) => toast_c.success(
                                                                "Message hidden".to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                            ),
                                                            Err(e) => toast_c.error(
                                                                e,
                                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                                            ),
                                                        }
                                                    });
                                                },
                                                EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                            if !is_own {
                                                button {
                                                    r#type: "button",
                                                    title: "Mute user in public chats (NIP-28)",
                                                    aria_label: "Mute user in chats",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let pk = pk_for_mute.clone();
                                                        let toast_c = toast;
                                                        spawn(async move {
                                                            match mute_channel_user(&pk, None).await {
                                                                Ok(()) => toast_c.success(
                                                                    "User muted in public chats".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                ),
                                                                Err(e) => toast_c.error(
                                                                    e,
                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                ),
                                                            }
                                                        });
                                                    },
                                                    VolumeXIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        })
                                    } else {
                                        None
                                    },
                                }
                            }
                        }
                    }
                }
            }

            ChatComposerBar {
                draft,
                sending: *sending.read(),
                placeholder: "Message channel…".to_string(),
                reply_banner,
                on_cancel_reply: move |_| reply_target.set(None),
                signed_out_label: "Sign in to chat in this channel".to_string(),
                on_send: handle_send,
            }
        }
    }
}

fn is_clean_chat_event(ev: &Event) -> bool {
    let pk = ev.pubkey.to_hex();
    let trusted = auth_store::get_pubkey()
        .as_deref()
        .is_some_and(|me| me.eq_ignore_ascii_case(&pk))
        || nostr_client::is_following_cached(&pk)
        || wot_store::is_known_or_trusted(&pk);
    matches!(
        crate::stores::social::content_policy::check_broadcast_spam(ev, trusted),
        nostrblue_protocol::anti_spam::SpamVerdict::Clean
    )
}

fn filter_broadcast_spam(events: Vec<Event>) -> Vec<Event> {
    events.into_iter().filter(is_clean_chat_event).collect()
}
