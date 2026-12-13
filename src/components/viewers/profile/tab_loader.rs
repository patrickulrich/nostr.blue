use crate::components::viewers::profile::loader::{
    build_tab_filter, load_likes_relays, load_tab_events, load_tab_events_db,
    prefetch_author_metadata, process_tab_events,
};
use crate::components::viewers::profile::types::{dedupe_articles_by_address, TabData};
use crate::components::viewers::profile::{MediaSubTab, ProfileTab};
use crate::components::viewers::profile_viewer::spawn_profile_repost_hydration;
use crate::hooks::use_stale_guard::StaleGuard;
use crate::stores::{nostr_client, profiles};
use crate::utils::article_meta::get_published_at;
use crate::utils::pagination::{clamped_cursor, is_likely_future, merge_page_events};
use crate::utils::repost::expand_events_for_prefetch;
use chrono::Utc;
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

/// Race the indexer fast path against the outbox (author write relays) for a
/// profile's kind 0. First `Ok(Some)` wins; if the winner returns `None`/`Err`
/// the remaining future is awaited as a fallback. Returns the metadata
/// together with the source event's `created_at` for strictly-newer
/// replacement decisions (kind 0 is replaceable; arrival order is not
/// freshness).
pub(crate) async fn race_profile_metadata(
    hex_pubkey: &str,
) -> std::result::Result<Option<(nostr::nips::nip01::Metadata, u64)>, String> {
    use futures::future::{select, Either};
    use futures::pin_mut;
    let indexer_fut = async {
        // Cold start: the indexers may still be handshaking. Wait (bounded)
        // so the fast path isn't forfeited to the "no indexer connected yet"
        // error — the outbox leg keeps racing in parallel, so this gate
        // never delays a profile the outbox can find first (issue #374).
        if let Some(client) = nostr_client::get_client() {
            let _ = crate::stores::relay::nip65::wait_for_indexer_connected(
                &client,
                Duration::from_secs(3),
            )
            .await;
        }
        nostr_client::fetch_metadata_from_indexers(hex_pubkey, Duration::from_secs(5)).await
    };
    let outbox_fut = nostr_client::fetch_metadata_targeted(hex_pubkey, Duration::from_secs(8));
    pin_mut!(indexer_fut, outbox_fut);
    match select(indexer_fut, outbox_fut).await {
        Either::Left((indexer_res, remaining_outbox)) => match indexer_res {
            Ok(found @ Some(_)) => Ok(found),
            _ => remaining_outbox.await,
        },
        Either::Right((outbox_res, remaining_indexer)) => match outbox_res {
            Ok(found @ Some(_)) => Ok(found),
            _ => remaining_indexer.await,
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_profile_metadata_load(
    pubkey_str: String,
    request_id: StaleGuard,
    mut profile_data: Signal<Option<nostr::nips::nip01::Metadata>>,
    mut loading: Signal<bool>,
    mut error: Signal<Option<String>>,
    mut metadata_error: Signal<Option<String>>,
    mut user_write_relays: Signal<Vec<String>>,
) {
    let current_id = request_id.current();
    let rid = request_id;
    spawn(async move {
        if rid.current() != current_id {
            return;
        }
        loading.set(true);
        metadata_error.set(None);
        let public_key = match crate::utils::nips::nip19::parse_pubkey(&pubkey_str) {
            Some(pk) => pk,
            None => {
                error.set(Some("Invalid public key".to_string()));
                loading.set(false);
                return;
            }
        };
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => {
                error.set(Some("Client not initialized".to_string()));
                loading.set(false);
                return;
            }
        };
        if rid.current() != current_id {
            return;
        }
        let hex_pubkey = public_key.to_hex();

        // Tier 1: LRU cache — serve immediately (stale-while-
        // revalidate). When the underlying kind-0 event is older
        // than 24h, race indexers/outbox in the background and
        // replace only on a strictly-newer result.
        if let Some(cached) = profiles::get_cached_profile(&hex_pubkey) {
            if rid.current() != current_id {
                return;
            }
            log::debug!("Loaded profile metadata from LRU cache");
            let displayed_created_at = cached
                .event_created_at
                .unwrap_or_else(|| cached.fetched_at.timestamp().max(0) as u64);
            let stale = cached.needs_revalidation();
            if stale {
                log::info!(
                    "Profile {} cache stale (kind-0 created_at {}); revalidating in background",
                    hex_pubkey,
                    displayed_created_at
                );
            }
            profile_data.set(Some(profiles::profile_to_metadata(&cached)));
            loading.set(false);
            let hex_bg = hex_pubkey.clone();
            let rid_bg = rid;
            let cid_bg = current_id;
            spawn(async move {
                let write_relays = crate::stores::relay::coverage::resolve_user_relays(
                    &hex_bg,
                    crate::stores::relay::coverage::RelayPurpose::Write,
                )
                .await;
                if rid_bg.current() == cid_bg && !write_relays.is_empty() {
                    user_write_relays.set(write_relays);
                }
            });
            if stale {
                let hex_rv = hex_pubkey.clone();
                let rid_rv = rid;
                let cid_rv = current_id;
                let mut profile_data_rv = profile_data;
                spawn(async move {
                    match race_profile_metadata(&hex_rv).await {
                        Ok(Some((metadata, created_at)))
                            if created_at > displayed_created_at
                                && rid_rv.current() == cid_rv =>
                        {
                            log::info!(
                                "Profile {} revalidated: newer kind 0 (created_at {} > {})",
                                hex_rv,
                                created_at,
                                displayed_created_at
                            );
                            profiles::cache_profile(&hex_rv, &metadata, Some(created_at));
                            profile_data_rv.set(Some(metadata));
                        }
                        Ok(_) => {
                            profiles::mark_profile_revalidated(&hex_rv);
                        }
                        Err(_) => {}
                    }
                });
            }
            return;
        }

        // Tier 2: SDK database. Query the raw kind-0 event (not
        // `database().metadata()`) so the event's `created_at` is
        // available for freshness decisions.
        let db_filter = Filter::new()
            .author(public_key)
            .kind(Kind::Metadata)
            .limit(1);
        if let Ok(db_events) = client.database().query(db_filter).await {
            if rid.current() != current_id {
                return;
            }
            if let Some(event) = db_events.into_iter().next() {
                log::info!(
                    "Profile {} tier-2 DB hit: kind-0 event {} created_at {}",
                    hex_pubkey,
                    event.id,
                    event.created_at
                );
                if let Ok(metadata) = nostr_client::parse_metadata_content(&event) {
                    let event_created_at = event.created_at.as_secs();
                    let stale = (Utc::now().timestamp() - event_created_at as i64).max(0)
                        >= crate::stores::profiles::CACHE_TTL_SECONDS;
                    profiles::cache_profile(&hex_pubkey, &metadata, Some(event_created_at));
                    profile_data.set(Some(metadata));
                    loading.set(false);
                    let hex_bg = hex_pubkey.clone();
                    let rid_bg = rid;
                    let cid_bg = current_id;
                    spawn(async move {
                        let write_relays = crate::stores::relay::coverage::resolve_user_relays(
                            &hex_bg,
                            crate::stores::relay::coverage::RelayPurpose::Write,
                        )
                        .await;
                        if rid_bg.current() == cid_bg && !write_relays.is_empty() {
                            user_write_relays.set(write_relays);
                        }
                    });
                    if stale {
                        log::info!(
                            "Profile {} DB kind 0 stale (created_at {}); revalidating in background",
                            hex_pubkey,
                            event_created_at
                        );
                        let hex_rv = hex_pubkey.clone();
                        let rid_rv = rid;
                        let cid_rv = current_id;
                        let mut profile_data_rv = profile_data;
                        spawn(async move {
                            match race_profile_metadata(&hex_rv).await {
                                Ok(Some((metadata, created_at)))
                                    if created_at > event_created_at
                                        && rid_rv.current() == cid_rv =>
                                {
                                    log::info!(
                                        "Profile {} revalidated: newer kind 0 (created_at {} > {})",
                                        hex_rv,
                                        created_at,
                                        event_created_at
                                    );
                                    profiles::cache_profile(
                                        &hex_rv,
                                        &metadata,
                                        Some(created_at),
                                    );
                                    profile_data_rv.set(Some(metadata));
                                }
                                Ok(_) => {
                                    profiles::mark_profile_revalidated(&hex_rv);
                                }
                                Err(_) => {}
                            }
                        });
                    }
                    return;
                }
            }
        }

        if rid.current() != current_id {
            return;
        }

        // Resolve write relays in the background (non-blocking) so the
        // metadata race isn't gated on a 5s kind-10002 network fetch.
        {
            let hex_bg = hex_pubkey.clone();
            let mut uwr = user_write_relays;
            let rid_bg = rid;
            let cid_bg = current_id;
            spawn(async move {
                let write_relays = crate::stores::relay::coverage::resolve_user_relays(
                    &hex_bg,
                    crate::stores::relay::coverage::RelayPurpose::Write,
                )
                .await;
                if rid_bg.current() == cid_bg && !write_relays.is_empty() {
                    uwr.set(write_relays);
                }
            });
        }

        // Tier 3: blocking race — indexers (fast path) vs outbox.
        let metadata_result = race_profile_metadata(&hex_pubkey).await;

        if rid.current() != current_id {
            return;
        }
        match metadata_result {
            Ok(Some((metadata, created_at))) => {
                log::debug!("Fetched profile metadata from race winner");
                profiles::cache_profile(&hex_pubkey, &metadata, Some(created_at));
                profile_data.set(Some(metadata));
            }
            Ok(None) => {
                log::debug!("No metadata found from any source");
                metadata_error.set(Some("No profile data found".to_string()));
                profile_data.set(Some(nostr::nips::nip01::Metadata::new()));
            }
            Err(e) => {
                log::error!("Failed to fetch profile metadata: {}", e);
                metadata_error.set(Some(format!("Failed to load: {}", e)));
                profile_data.set(Some(nostr::nips::nip01::Metadata::new()));
            }
        }
        if rid.current() == current_id {
            loading.set(false);
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_profile_tab_load(
    pubkey_str: String,
    tab: ProfileTab,
    request_id: StaleGuard,
    mut tab_data: Signal<HashMap<ProfileTab, TabData>>,
    mut loading_events: Signal<bool>,
    mut current_tab_has_more: Signal<bool>,
    mut post_count: Signal<usize>,
    user_write_relays: Signal<Vec<String>>,
) {
    let already_loaded = tab_data.read().get(&tab).map(|d| d.loaded).unwrap_or(false);
    if already_loaded {
        let has_more = tab_data
            .read()
            .get(&tab)
            .map(|d| d.has_more)
            .unwrap_or(true);
        current_tab_has_more.set(has_more);
        return;
    }
    loading_events.set(true);
    let pubkey_for_relay = pubkey_str.clone();
    let tab_for_relay = tab.clone();
    let current_id = request_id.current();
    let rid = request_id;
    spawn(async move {
        if rid.current() != current_id {
            return;
        }
        match load_tab_events_db(&pubkey_str, &tab, None).await {
            Ok(db_outcome) => {
                if rid.current() != current_id {
                    return;
                }
                let oldest_ts = db_outcome.oldest_cursor;
                let has_more = true;
                if matches!(tab, ProfileTab::Posts) {
                    post_count.set(db_outcome.events.len());
                }
                if !db_outcome.events.is_empty() {
                    let mut data_map = tab_data.read().clone();
                    data_map.insert(
                        tab.clone(),
                        TabData {
                            events: db_outcome.events.clone(),
                            oldest_timestamp: oldest_ts,
                            has_more,
                            loaded: true,
                        },
                    );
                    tab_data.set(data_map);
                    current_tab_has_more.set(has_more);
                    loading_events.set(false);
                    log::info!(
                        "Phase 1 complete: showing {} events from DB instantly",
                        db_outcome.events.len()
                    );
                    let db_events_for_metadata = expand_events_for_prefetch(&db_outcome.events);
                    spawn(async move {
                        crate::utils::profile_prefetch::prefetch_event_authors_with_relays(
                            &db_events_for_metadata,
                        )
                        .await;
                    });
                    spawn_profile_repost_hydration(&db_outcome.events);
                } else {
                    log::info!("Phase 1: DB returned 0 events, waiting for relay phase");
                }
            }
            Err(e) => {
                log::warn!("DB phase failed: {}, will try relays", e);
            }
        }
        if rid.current() != current_id {
            return;
        }
        spawn(async move {
            if rid.current() != current_id {
                loading_events.set(false);
                return;
            }
            crate::stores::relay::wait_for_user_relays(
                Duration::from_millis(500),
                "profile_tab_events",
            )
            .await;
            if rid.current() != current_id {
                loading_events.set(false);
                return;
            }
            let public_key_for_relay = match crate::utils::nips::nip19::parse_pubkey(&pubkey_for_relay) {
                Some(pk) => pk,
                None => {
                    loading_events.set(false);
                    return;
                }
            };
            let known_relays = user_write_relays.read().clone();
            if nostr_client::get_client().is_none() {
                loading_events.set(false);
                return;
            }
            if matches!(
                tab_for_relay,
                ProfileTab::Media(MediaSubTab::Videos) | ProfileTab::Media(MediaSubTab::Verts)
            ) {
                if let Some(client) = nostr_client::get_client() {
                    crate::stores::relay::ensure_video_relay_connected_bounded(
                        &client,
                        Duration::from_secs(5),
                    )
                    .await;
                    if rid.current() != current_id {
                        loading_events.set(false);
                        return;
                    }
                }
            }
            let filter = build_tab_filter(public_key_for_relay, &tab_for_relay, None, 100);

            if matches!(tab_for_relay, ProfileTab::Likes) {
                match load_likes_relays(public_key_for_relay, None).await {
                    Ok(relay_outcome) => {
                        if rid.current() != current_id {
                            loading_events.set(false);
                            return;
                        }
                        let mut data_map = tab_data.read().clone();
                        let existing_data = data_map
                            .get(&tab_for_relay)
                            .cloned()
                            .unwrap_or_default();
                        let existing_ids: std::collections::HashSet<_> =
                            existing_data.events.iter().map(|e| e.id).collect();
                        let new_events: Vec<_> = relay_outcome
                            .events
                            .into_iter()
                            .filter(|e| !existing_ids.contains(&e.id))
                            .collect();
                        if !new_events.is_empty() {
                            let mut merged = existing_data.events;
                            merged.extend(new_events.clone());
                            merged.sort_by_key(|e| std::cmp::Reverse(e.created_at));
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: merged,
                                    oldest_timestamp: None,
                                    has_more: false,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                        }
                    }
                    Err(e) => log::warn!("Likes relay phase failed: {}", e),
                }
                if rid.current() == current_id {
                    loading_events.set(false);
                }
                return;
            }
            if matches!(tab_for_relay, ProfileTab::Zaps(_)) {
                match load_tab_events(&pubkey_for_relay, &tab_for_relay, None).await {
                    Ok(outcome) => {
                        if rid.current() != current_id {
                            loading_events.set(false);
                            return;
                        }
                        let mut data_map = tab_data.read().clone();
                        let existing = data_map
                            .get(&tab_for_relay)
                            .cloned()
                            .unwrap_or_default();
                        let existing_ids: std::collections::HashSet<_> =
                            existing.events.iter().map(|e| e.id).collect();
                        let new_events: Vec<_> = outcome
                            .events
                            .into_iter()
                            .filter(|e| !existing_ids.contains(&e.id))
                            .collect();
                        if !new_events.is_empty() {
                            let mut merged = existing.events;
                            merged.extend(new_events);
                            merged.sort_by_key(|e| std::cmp::Reverse(e.created_at));
                            let zaps_cursor = merged.iter().map(|e| e.created_at.as_secs()).min();
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: merged,
                                    oldest_timestamp: zaps_cursor,
                                    has_more: true,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            current_tab_has_more.set(true);
                        } else {
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: existing.events,
                                    oldest_timestamp: existing.oldest_timestamp,
                                    has_more: false,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            current_tab_has_more.set(false);
                        }
                    }
                    Err(e) => log::warn!("Zaps relay phase failed: {}", e),
                }
                if rid.current() == current_id {
                    loading_events.set(false);
                }
                return;
            }

            // Stream events from the author's outbox relays for
            // progressive UI updates.
            let collector =
                crate::utils::debounced_collector::DebouncedCollector::<NostrEvent>::new(50);
            let all_streamed: std::rc::Rc<std::cell::RefCell<Vec<NostrEvent>>> =
                std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let td_stream = tab_data;
            let tfr_stream = tab_for_relay.clone();
            let pc_stream = post_count;
            let rid_stream = rid;
            let cid_stream = current_id;

            let stream_result = nostr_client::stream_profile_events_from_relays(
                filter,
                &known_relays,
                Duration::from_secs(8),
                {
                    let collector = collector.clone();
                    let all_streamed = all_streamed.clone();
                    move |event| {
                        if rid_stream.current() != cid_stream {
                            return;
                        }
                        if is_likely_future(event.created_at) {
                            return;
                        }
                        all_streamed.borrow_mut().push(event.clone());
                        collector.extend(std::iter::once(event), {
                            let mut td = td_stream;
                            let tfr = tfr_stream.clone();
                            let mut pc = pc_stream;
                            move |batch| {
                                if rid_stream.current() != cid_stream {
                                    return;
                                }
                                spawn_profile_repost_hydration(&batch);
                                let processed = process_tab_events(batch, &tfr);
                                if processed.is_empty() {
                                    return;
                                }
                                let mut data_map = td.read().clone();
                                let existing =
                                    data_map.get(&tfr).cloned().unwrap_or_default();
                                let existing_ids: std::collections::HashSet<_> =
                                    existing.events.iter().map(|e| e.id).collect();
                                let new: Vec<_> = processed
                                    .into_iter()
                                    .filter(|e| !existing_ids.contains(&e.id))
                                    .collect();
                                if new.is_empty() {
                                    return;
                                }
                                let mut merged = existing.events;
                                merged.extend(new);
                                if matches!(tfr, ProfileTab::Articles) {
                                    merged = dedupe_articles_by_address(merged);
                                    merged.sort_by_key(|e| {
                                        std::cmp::Reverse(get_published_at(e))
                                    });
                                } else {
                                    merged
                                        .sort_by_key(|e| std::cmp::Reverse(e.created_at));
                                }
                                let oldest_ts = if matches!(tfr, ProfileTab::Articles) {
                                    merged.iter().map(get_published_at).min()
                                } else {
                                    merged.iter().map(|e| e.created_at.as_secs()).min()
                                };
                                let merged_len = merged.len();
                                data_map.insert(
                                    tfr.clone(),
                                    TabData {
                                        events: merged,
                                        oldest_timestamp: oldest_ts,
                                        has_more: true,
                                        loaded: true,
                                    },
                                );
                                td.set(data_map);
                                if matches!(tfr, ProfileTab::Posts) {
                                    pc.set(merged_len);
                                }
                            }
                        });
                    }
                },
            )
            .await;

            if let Err(e) = &stream_result {
                log::warn!("Profile tab stream error for {:?}: {}", tab_for_relay, e);
            }

            if rid.current() != current_id {
                loading_events.set(false);
                return;
            }

            // Flush any events buffered after the last debounce window.
            let tail = collector.drain();
            if !tail.is_empty() {
                spawn_profile_repost_hydration(&tail);
                let processed = process_tab_events(tail, &tab_for_relay);
                let mut data_map = tab_data.read().clone();
                let existing = data_map
                    .get(&tab_for_relay)
                    .cloned()
                    .unwrap_or_default();
                let existing_ids: std::collections::HashSet<_> =
                    existing.events.iter().map(|e| e.id).collect();
                let new: Vec<_> = processed
                    .into_iter()
                    .filter(|e| !existing_ids.contains(&e.id))
                    .collect();
                if !new.is_empty() {
                    let mut merged = existing.events;
                    merged.extend(new);
                    if matches!(tab_for_relay, ProfileTab::Articles) {
                        merged = dedupe_articles_by_address(merged);
                        merged.sort_by_key(|e| std::cmp::Reverse(get_published_at(e)));
                    } else {
                        merged.sort_by_key(|e| std::cmp::Reverse(e.created_at));
                    }
                    let oldest_ts = if matches!(tab_for_relay, ProfileTab::Articles) {
                        merged.iter().map(get_published_at).min()
                    } else {
                        merged.iter().map(|e| e.created_at.as_secs()).min()
                    };
                    let merged_len = merged.len();
                    data_map.insert(
                        tab_for_relay.clone(),
                        TabData {
                            events: merged,
                            oldest_timestamp: oldest_ts,
                            has_more: true,
                            loaded: true,
                        },
                    );
                    tab_data.set(data_map);
                    if matches!(tab_for_relay, ProfileTab::Posts) {
                        post_count.set(merged_len);
                    }
                }
            }

            let total = all_streamed.borrow().len();
            let stream_has_more = total >= 100;
            let mut final_has_more = stream_has_more;
            {
                let mut data_map = tab_data.read().clone();
                if let Some(data) = data_map.get_mut(&tab_for_relay) {
                    data.has_more = data.has_more || stream_has_more;
                    data.loaded = true;
                    final_has_more = data.has_more;
                }
                tab_data.set(data_map);
            }
            current_tab_has_more.set(final_has_more);
            log::info!(
                "Phase 2 stream: received {} events for {:?} (has_more: {})",
                total,
                tab_for_relay,
                final_has_more
            );

            let events_for_prefetch = expand_events_for_prefetch(&all_streamed.borrow());
            if !events_for_prefetch.is_empty() {
                spawn(async move {
                    prefetch_author_metadata(&events_for_prefetch).await;
                });
            }

            if rid.current() == current_id {
                loading_events.set(false);
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_load_more_events(
    pubkey_str: String,
    tab: ProfileTab,
    until: Option<u64>,
    request_id: StaleGuard,
    mut tab_data: Signal<HashMap<ProfileTab, TabData>>,
    mut loading_events: Signal<bool>,
    mut current_tab_has_more: Signal<bool>,
    mut post_count: Signal<usize>,
) {
    let current_id = request_id.current();
    let rid = request_id;
    loading_events.set(true);
    spawn(async move {
        match load_tab_events(&pubkey_str, &tab, until).await {
            Ok(outcome) => {
                if rid.current() != current_id {
                    return;
                }
                let mut post_count_next: Option<usize> = None;
                let mut has_more_next: Option<bool> = None;
                tab_data.with_mut(|data_map| {
                    if let Some(data) = data_map.get_mut(&tab) {
                        let (merged, appended) = merge_page_events(
                            std::mem::take(&mut data.events),
                            outcome.events.clone(),
                        );
                        data.events = merged;
                        if matches!(tab, ProfileTab::Articles) {
                            let prev = std::mem::take(&mut data.events);
                            data.events = dedupe_articles_by_address(prev);
                            data.events
                                .sort_by_key(|e| std::cmp::Reverse(get_published_at(e)));
                        }
                        data.oldest_timestamp =
                            clamped_cursor(data.oldest_timestamp, outcome.oldest_cursor);
                        let has_more_val = outcome
                            .reached_end
                            .map(|ended| !ended)
                            .unwrap_or(appended > 0);
                        data.has_more = has_more_val;
                        if tab == ProfileTab::Posts {
                            post_count_next = Some(data.events.len());
                        }
                        has_more_next = Some(has_more_val);
                        log::info!(
                            "load_more: got {} events ({} new, {} dupes), has_more={}",
                            outcome.events.len(),
                            appended,
                            outcome.events.len() - appended,
                            has_more_val
                        );
                    }
                });
                if let Some(count) = post_count_next {
                    post_count.set(count);
                }
                if let Some(val) = has_more_next {
                    current_tab_has_more.set(val);
                }
                spawn_profile_repost_hydration(&outcome.events);
                let events_for_prefetch = expand_events_for_prefetch(&outcome.events);
                spawn(async move {
                    prefetch_author_metadata(&events_for_prefetch).await;
                });
            }
            Err(e) => {
                if rid.current() != current_id {
                    return;
                }
                log::error!("Failed to load more events: {}", e);
                current_tab_has_more.set(false);
                tab_data.with_mut(|data_map| {
                    if let Some(data) = data_map.get_mut(&tab) {
                        data.has_more = false;
                    }
                });
            }
        }
        if rid.current() == current_id {
            loading_events.set(false);
        }
    });
}
