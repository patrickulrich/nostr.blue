use nostrblue_protocol::CompactSortExt;
use crate::components::viewers::profile::loader::{
    build_tab_filter, load_likes_relays, load_mutual_interactions_relays, load_profile_packs_and_lists,
    load_profile_relays, load_tab_events, load_tab_events_db, merge_likes_preserving_order,
    prefetch_author_metadata, process_tab_events,
};
use crate::components::viewers::profile::types::{
    dedupe_articles_by_address, ProfilePacksData, ProfileRelaysData, TabData,
};
use crate::components::viewers::profile::{MediaSubTab, ProfileTab};
use crate::components::viewers::profile_viewer::spawn_profile_repost_hydration;
use crate::hooks::use_stale_guard::StaleGuard;
use crate::platform::timestamp::now_secs;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::article_meta::get_published_at;
use crate::utils::pagination::{clamped_cursor, is_likely_future, merge_page_events};
use crate::utils::repost::expand_events_for_prefetch;
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

fn extract_nip30_emojis_from_event(event: &NostrEvent) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(|v| v.as_str()) == Some("emoji")
            && let (Some(shortcode), Some(url)) = (s.get(1), s.get(2))
            && crate::utils::custom_emoji::is_valid_shortcode(shortcode)
            && crate::utils::validation::is_valid_http_url(url)
        {
            map.insert(shortcode.clone(), url.clone());
        }
    }
    map
}

async fn load_profile_emoji_map_from_db(
    client: &Client,
    public_key: PublicKey,
) -> HashMap<String, String> {
    let filter = Filter::new()
        .author(public_key)
        .kind(Kind::Metadata)
        .limit(1);
    if let Ok(events) = client.database().query(filter).await
        && let Some(ev) = events
            .into_iter()
            .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        return extract_nip30_emojis_from_event(&ev);
    }
    HashMap::new()
}

/// Race the indexer fast path against the outbox (author write relays) for a
/// profile's kind 0. First `Ok(Some)` wins; if the winner returns `None`/`Err`
/// the remaining future is awaited as a fallback.
pub(crate) async fn race_profile_metadata(
    hex_pubkey: &str,
) -> std::result::Result<Option<(nostr::nips::nip01::Metadata, u64)>, String> {
    use futures::future::{select, Either};
    use futures::pin_mut;
    let indexer_fut = async {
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
    mut profile_emojis: Signal<HashMap<String, String>>,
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

        // Tier 1: LRU cache — serve immediately (stale-while-revalidate).
        if let Some(cached) = profiles::get_cached_profile(&hex_pubkey) {
            if rid.current() != current_id {
                return;
            }
            let displayed_created_at = cached
                .event_created_at
                .unwrap_or_else(|| cached.fetched_at.timestamp().max(0) as u64);
            let stale = cached.needs_revalidation();
            profile_data.set(Some(profiles::profile_to_metadata(&cached)));
            loading.set(false);

            // Hydrate NIP-30 bio custom emojis from DB in the background.
            let client_emoji = client.clone();
            spawn(async move {
                let emojis = load_profile_emoji_map_from_db(&client_emoji, public_key).await;
                if rid.current() == current_id && !emojis.is_empty() {
                    profile_emojis.set(emojis);
                }
            });

            let hex_bg = hex_pubkey.clone();
            spawn(async move {
                let write_relays = crate::stores::relay::coverage::resolve_user_relays(
                    &hex_bg,
                    crate::stores::relay::coverage::RelayPurpose::Write,
                )
                .await;
                let write_relays = crate::stores::relay::coverage::append_supplementary_hints(
                    &hex_bg,
                    write_relays,
                );
                if rid.current() == current_id && !write_relays.is_empty() {
                    user_write_relays.set(write_relays);
                }
            });
            if stale {
                let hex_rv = hex_pubkey.clone();
                let mut profile_data_rv = profile_data;
                let client_rv = client.clone();
                spawn(async move {
                    match race_profile_metadata(&hex_rv).await {
                        Ok(Some((metadata, created_at)))
                            if created_at > displayed_created_at && rid.current() == current_id =>
                        {
                            profiles::cache_profile(&hex_rv, &metadata, Some(created_at));
                            profile_data_rv.set(Some(metadata));
                            let emojis =
                                load_profile_emoji_map_from_db(&client_rv, public_key).await;
                            if rid.current() == current_id && !emojis.is_empty() {
                                profile_emojis.set(emojis);
                            }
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

        // Tier 2: SDK database.
        let db_filter = Filter::new()
            .author(public_key)
            .kind(Kind::Metadata)
            .limit(1);
        if let Ok(db_events) = client.database().query(db_filter).await {
            if rid.current() != current_id {
                return;
            }
            if let Some(event) = db_events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
                && let Ok(metadata) = nostr_client::parse_metadata_content(&event)
            {
                let emojis = extract_nip30_emojis_from_event(&event);
                if !emojis.is_empty() {
                    profile_emojis.set(emojis);
                }
                let event_created_at = event.created_at.as_secs();
                let stale = now_secs().saturating_sub(event_created_at)
                    >= crate::stores::profiles::CACHE_TTL_SECONDS as u64;
                profiles::cache_profile(&hex_pubkey, &metadata, Some(event_created_at));
                profile_data.set(Some(metadata));
                loading.set(false);
                let hex_bg = hex_pubkey.clone();
                spawn(async move {
                    let write_relays = crate::stores::relay::coverage::resolve_user_relays(
                        &hex_bg,
                        crate::stores::relay::coverage::RelayPurpose::Write,
                    )
                    .await;
                    let write_relays = crate::stores::relay::coverage::append_supplementary_hints(
                        &hex_bg,
                        write_relays,
                    );
                    if rid.current() == current_id && !write_relays.is_empty() {
                        user_write_relays.set(write_relays);
                    }
                });
                if stale {
                    let hex_rv = hex_pubkey.clone();
                    let mut profile_data_rv = profile_data;
                    let client_rv = client.clone();
                    spawn(async move {
                        match race_profile_metadata(&hex_rv).await {
                            Ok(Some((metadata, created_at)))
                                if created_at > event_created_at && rid.current() == current_id =>
                            {
                                profiles::cache_profile(&hex_rv, &metadata, Some(created_at));
                                profile_data_rv.set(Some(metadata));
                                let emojis =
                                    load_profile_emoji_map_from_db(&client_rv, public_key).await;
                                if rid.current() == current_id && !emojis.is_empty() {
                                    profile_emojis.set(emojis);
                                }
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

        if rid.current() != current_id {
            return;
        }

        // Resolve write relays in the background (non-blocking) with supplementary hints.
        {
            let hex_bg = hex_pubkey.clone();
            let mut uwr = user_write_relays;
            spawn(async move {
                let write_relays = crate::stores::relay::coverage::resolve_user_relays(
                    &hex_bg,
                    crate::stores::relay::coverage::RelayPurpose::Write,
                )
                .await;
                let write_relays = crate::stores::relay::coverage::append_supplementary_hints(
                    &hex_bg,
                    write_relays,
                );
                if rid.current() == current_id && !write_relays.is_empty() {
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
                profiles::cache_profile(&hex_pubkey, &metadata, Some(created_at));
                profile_data.set(Some(metadata));
                let emojis = load_profile_emoji_map_from_db(&client, public_key).await;
                if rid.current() == current_id && !emojis.is_empty() {
                    profile_emojis.set(emojis);
                }
            }
            Ok(None) => {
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

fn set_has_more_if_active(
    active_tab: Signal<ProfileTab>,
    tab: &ProfileTab,
    mut current_tab_has_more: Signal<bool>,
    val: bool,
) {
    if *active_tab.peek() == *tab {
        current_tab_has_more.set(val);
    }
}

pub(crate) fn spawn_profile_relays_load(
    pubkey_str: String,
    request_id: StaleGuard,
    mut relays_data: Signal<ProfileRelaysData>,
) {
    if relays_data.peek().loaded {
        return;
    }
    let Some(public_key) = crate::utils::nips::nip19::parse_pubkey(&pubkey_str) else {
        return;
    };
    let current_id = request_id.current();
    spawn(async move {
        let data = load_profile_relays(public_key).await;
        if request_id.current() == current_id {
            relays_data.set(data);
        }
    });
}

pub(crate) fn spawn_profile_packs_load(
    pubkey_str: String,
    request_id: StaleGuard,
    mut packs_data: Signal<ProfilePacksData>,
) {
    if packs_data.peek().loaded {
        return;
    }
    let Some(public_key) = crate::utils::nips::nip19::parse_pubkey(&pubkey_str) else {
        return;
    };
    let current_id = request_id.current();
    spawn(async move {
        let data = load_profile_packs_and_lists(public_key).await;
        if request_id.current() == current_id {
            packs_data.set(data);
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_profile_tab_load(
    pubkey_str: String,
    tab: ProfileTab,
    active_tab: Signal<ProfileTab>,
    request_id: StaleGuard,
    mut tab_data: Signal<HashMap<ProfileTab, TabData>>,
    mut loading_events: Signal<bool>,
    current_tab_has_more: Signal<bool>,
    mut post_count: Signal<usize>,
    mut user_write_relays: Signal<Vec<String>>,
) {
    if matches!(tab, ProfileTab::Relays | ProfileTab::Packs) {
        set_has_more_if_active(active_tab, &tab, current_tab_has_more, false);
        loading_events.set(false);
        return;
    }
    let already_loaded = tab_data.read().get(&tab).map(|d| d.loaded).unwrap_or(false);
    if already_loaded {
        let has_more = tab_data
            .read()
            .get(&tab)
            .map(|d| d.has_more)
            .unwrap_or(true);
        set_has_more_if_active(active_tab, &tab, current_tab_has_more, has_more);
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
                    let db_events_for_prefetch = expand_events_for_prefetch(&db_outcome.events);
                    spawn_profile_repost_hydration(&db_outcome.events);
                    let mut data_map = tab_data.read().clone();
                    data_map.insert(
                        tab.clone(),
                        TabData {
                            events: Rc::new(db_outcome.events),
                            reaction_times: db_outcome.reaction_times,
                            oldest_timestamp: oldest_ts,
                            has_more,
                            loaded: true,
                        },
                    );
                    tab_data.set(data_map);
                    set_has_more_if_active(active_tab, &tab, current_tab_has_more, has_more);
                    loading_events.set(false);
                    spawn(async move {
                        crate::utils::profile_prefetch::prefetch_event_authors_with_relays(
                            &db_events_for_prefetch,
                        )
                        .await;
                    });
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
            let public_key_for_relay =
                match crate::utils::nips::nip19::parse_pubkey(&pubkey_for_relay) {
                    Some(pk) => pk,
                    None => {
                        loading_events.set(false);
                        return;
                    }
                };
            let hex_pk = public_key_for_relay.to_hex();
            if nostr_client::get_client().is_none() {
                loading_events.set(false);
                return;
            }

            // Mutual interactions tab: 2-way merge between viewer & profile.
            if matches!(tab_for_relay, ProfileTab::Mutual) {
                let viewer_pk = auth_store::get_pubkey()
                    .and_then(|s| crate::utils::nips::nip19::parse_pubkey(&s));
                let mut data_map = tab_data.read().clone();
                let existing = data_map
                    .get(&tab_for_relay)
                    .cloned()
                    .unwrap_or_default();
                match viewer_pk {
                    Some(vpk) => match load_mutual_interactions_relays(vpk, public_key_for_relay, None).await {
                        Ok(outcome) => {
                            if rid.current() != current_id {
                                loading_events.set(false);
                                return;
                            }
                            let (mut merged, _) =
                                merge_page_events(existing.events.to_vec(), outcome.events.clone());
                            merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                            let cursor = merged
                                .last()
                                .map(|e| e.created_at.as_secs().saturating_sub(1))
                                .or(outcome.oldest_cursor);
                            let has_more = outcome.reached_end.map(|end| !end).unwrap_or(false)
                                && cursor.is_some();
                            let prefetch_evs = expand_events_for_prefetch(&merged);
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: Rc::new(merged),
                                    reaction_times: HashMap::new(),
                                    oldest_timestamp: cursor,
                                    has_more,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            set_has_more_if_active(
                                active_tab,
                                &tab_for_relay,
                                current_tab_has_more,
                                has_more,
                            );
                            if !prefetch_evs.is_empty() {
                                spawn(async move {
                                    prefetch_author_metadata(&prefetch_evs).await;
                                });
                            }
                        }
                        Err(e) => {
                            log::warn!("Mutual interactions relay phase failed: {}", e);
                            if rid.current() == current_id {
                                data_map.insert(
                                    tab_for_relay.clone(),
                                    TabData {
                                        events: existing.events,
                                        reaction_times: HashMap::new(),
                                        oldest_timestamp: existing.oldest_timestamp,
                                        has_more: false,
                                        loaded: true,
                                    },
                                );
                                tab_data.set(data_map);
                                set_has_more_if_active(
                                    active_tab,
                                    &tab_for_relay,
                                    current_tab_has_more,
                                    false,
                                );
                            }
                        }
                    },
                    None => {
                        data_map.insert(
                            tab_for_relay.clone(),
                            TabData {
                                events: Rc::new(Vec::new()),
                                reaction_times: HashMap::new(),
                                oldest_timestamp: None,
                                has_more: false,
                                loaded: true,
                            },
                        );
                        tab_data.set(data_map);
                        set_has_more_if_active(
                            active_tab,
                            &tab_for_relay,
                            current_tab_has_more,
                            false,
                        );
                    }
                }
                if rid.current() == current_id {
                    loading_events.set(false);
                }
                return;
            }

            if matches!(tab_for_relay, ProfileTab::Likes) {
                let mut data_map = tab_data.read().clone();
                let existing_data = data_map
                    .get(&tab_for_relay)
                    .cloned()
                    .unwrap_or_default();
                match load_likes_relays(public_key_for_relay, None).await {
                    Ok(relay_outcome) => {
                        if rid.current() != current_id {
                            loading_events.set(false);
                            return;
                        }
                        let (merged, reaction_times, _) = merge_likes_preserving_order(
                            &existing_data.events,
                            &existing_data.reaction_times,
                            relay_outcome.events,
                            relay_outcome.reaction_times,
                        );
                        let has_more =
                            relay_outcome.relay_count >= 50 && relay_outcome.oldest_cursor.is_some();
                        let prefetch_evs = expand_events_for_prefetch(&merged);
                        data_map.insert(
                            tab_for_relay.clone(),
                            TabData {
                                events: Rc::new(merged),
                                reaction_times,
                                oldest_timestamp: relay_outcome
                                    .oldest_cursor
                                    .or(existing_data.oldest_timestamp),
                                has_more,
                                loaded: true,
                            },
                        );
                        tab_data.set(data_map);
                        set_has_more_if_active(
                            active_tab,
                            &tab_for_relay,
                            current_tab_has_more,
                            has_more,
                        );
                        if !prefetch_evs.is_empty() {
                            spawn(async move {
                                prefetch_author_metadata(&prefetch_evs).await;
                            });
                        }
                    }
                    Err(e) => {
                        log::warn!("Likes relay phase failed: {}", e);
                        if rid.current() == current_id {
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: existing_data.events,
                                    reaction_times: existing_data.reaction_times,
                                    oldest_timestamp: existing_data.oldest_timestamp,
                                    has_more: false,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            set_has_more_if_active(
                                active_tab,
                                &tab_for_relay,
                                current_tab_has_more,
                                false,
                            );
                        }
                    }
                }
                if rid.current() == current_id {
                    loading_events.set(false);
                }
                return;
            }

            if matches!(tab_for_relay, ProfileTab::Zaps(_)) {
                let mut data_map = tab_data.read().clone();
                let existing = data_map
                    .get(&tab_for_relay)
                    .cloned()
                    .unwrap_or_default();
                match load_tab_events(&hex_pk, &tab_for_relay, None).await {
                    Ok(outcome) => {
                        if rid.current() != current_id {
                            loading_events.set(false);
                            return;
                        }
                        let existing_ids: HashSet<_> =
                            existing.events.iter().map(|e| e.id).collect();
                        let new_events: Vec<_> = outcome
                            .events
                            .into_iter()
                            .filter(|e| !existing_ids.contains(&e.id))
                            .collect();
                        if !new_events.is_empty() {
                            let mut merged = existing.events.to_vec();
                            merged.extend(new_events);
                            merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                            let zaps_cursor = merged
                                .iter()
                                .map(|e| e.created_at.as_secs())
                                .min()
                                .map(|ts| ts.saturating_sub(1));
                            let has_more = outcome.relay_count >= 50 && zaps_cursor.is_some();
                            let prefetch_evs = expand_events_for_prefetch(&merged);
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: Rc::new(merged),
                                    reaction_times: HashMap::new(),
                                    oldest_timestamp: zaps_cursor,
                                    has_more,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            set_has_more_if_active(
                                active_tab,
                                &tab_for_relay,
                                current_tab_has_more,
                                has_more,
                            );
                            if !prefetch_evs.is_empty() {
                                spawn(async move {
                                    prefetch_author_metadata(&prefetch_evs).await;
                                });
                            }
                        } else {
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: existing.events,
                                    reaction_times: HashMap::new(),
                                    oldest_timestamp: existing.oldest_timestamp,
                                    has_more: false,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            set_has_more_if_active(
                                active_tab,
                                &tab_for_relay,
                                current_tab_has_more,
                                false,
                            );
                        }
                    }
                    Err(e) => {
                        log::warn!("Zaps relay phase failed: {}", e);
                        if rid.current() == current_id {
                            data_map.insert(
                                tab_for_relay.clone(),
                                TabData {
                                    events: existing.events,
                                    reaction_times: HashMap::new(),
                                    oldest_timestamp: existing.oldest_timestamp,
                                    has_more: false,
                                    loaded: true,
                                },
                            );
                            tab_data.set(data_map);
                            set_has_more_if_active(
                                active_tab,
                                &tab_for_relay,
                                current_tab_has_more,
                                false,
                            );
                        }
                    }
                }
                if rid.current() == current_id {
                    loading_events.set(false);
                }
                return;
            }

            // Pre-resolve author write relays + supplementary `nprofile` hints
            // BEFORE opening the relay stream so cold-start navigations hit
            // the author's outbox on the very first REQ.
            let mut known_relays = user_write_relays.peek().clone();
            if known_relays.is_empty() {
                known_relays = crate::stores::relay::coverage::resolve_user_relays(
                    &hex_pk,
                    crate::stores::relay::coverage::RelayPurpose::Write,
                )
                .await;
                known_relays = crate::stores::relay::coverage::append_supplementary_hints(
                    &hex_pk,
                    known_relays,
                );
                if rid.current() != current_id {
                    loading_events.set(false);
                    return;
                }
                if !known_relays.is_empty() {
                    user_write_relays.set(known_relays.clone());
                }
            } else {
                known_relays = crate::stores::relay::coverage::append_supplementary_hints(
                    &hex_pk,
                    known_relays,
                );
            }

            if matches!(
                tab_for_relay,
                ProfileTab::Media(MediaSubTab::Videos) | ProfileTab::Media(MediaSubTab::Verts)
            ) && let Some(client) = nostr_client::get_client()
            {
                if let Some(video_url) = crate::stores::relay::ensure_video_relay_url(
                    &client,
                    Duration::from_secs(3),
                )
                .await
                    && !known_relays
                        .iter()
                        .any(|u| u.eq_ignore_ascii_case(&video_url))
                {
                    known_relays.push(video_url);
                }
                if rid.current() != current_id {
                    loading_events.set(false);
                    return;
                }
            }
            let filter = build_tab_filter(public_key_for_relay, &tab_for_relay, None, 100);

            // Stream events from the author's outbox relays for progressive UI updates.
            let collector =
                crate::utils::debounced_collector::DebouncedCollector::<NostrEvent>::new(50);
            let all_streamed: Rc<std::cell::RefCell<Vec<NostrEvent>>> =
                Rc::new(std::cell::RefCell::new(Vec::new()));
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
                                let existing_ids: HashSet<_> =
                                    existing.events.iter().map(|e| e.id).collect();
                                let new: Vec<_> = processed
                                    .into_iter()
                                    .filter(|e| !existing_ids.contains(&e.id))
                                    .collect();
                                if new.is_empty() {
                                    return;
                                }
                                let mut merged = existing.events.to_vec();
                                merged.extend(new);
                                if matches!(tfr, ProfileTab::Articles) {
                                    merged = dedupe_articles_by_address(merged);
                                    merged.sort_compact_by_key(|e| {
                                        std::cmp::Reverse(get_published_at(e))
                                    });
                                } else if matches!(tfr, ProfileTab::Events) {
                                    merged = dedupe_articles_by_address(merged);
                                    crate::stores::calendar_store::cache_calendar_events(&merged);
                                    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                                } else {
                                    merged
                                        .sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                                }
                                let oldest_ts = merged
                                    .iter()
                                    .map(|e| e.created_at.as_secs())
                                    .min()
                                    .map(|ts| ts.saturating_sub(1));
                                let merged_len = merged.len();
                                data_map.insert(
                                    tfr.clone(),
                                    TabData {
                                        events: Rc::new(merged),
                                        reaction_times: HashMap::new(),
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

            let tail = collector.drain();
            if !tail.is_empty() {
                spawn_profile_repost_hydration(&tail);
                let processed = process_tab_events(tail, &tab_for_relay);
                let mut data_map = tab_data.read().clone();
                let existing = data_map
                    .get(&tab_for_relay)
                    .cloned()
                    .unwrap_or_default();
                let existing_ids: HashSet<_> = existing.events.iter().map(|e| e.id).collect();
                let new: Vec<_> = processed
                    .into_iter()
                    .filter(|e| !existing_ids.contains(&e.id))
                    .collect();
                if !new.is_empty() {
                    let mut merged = existing.events.to_vec();
                    merged.extend(new);
                    if matches!(tab_for_relay, ProfileTab::Articles) {
                        merged = dedupe_articles_by_address(merged);
                        merged.sort_compact_by_key(|e| std::cmp::Reverse(get_published_at(e)));
                    } else if matches!(tab_for_relay, ProfileTab::Events) {
                        merged = dedupe_articles_by_address(merged);
                        crate::stores::calendar_store::cache_calendar_events(&merged);
                        merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                    } else {
                        merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                    }
                    let oldest_ts = merged
                        .iter()
                        .map(|e| e.created_at.as_secs())
                        .min()
                        .map(|ts| ts.saturating_sub(1));
                    let merged_len = merged.len();
                    data_map.insert(
                        tab_for_relay.clone(),
                        TabData {
                            events: Rc::new(merged),
                            reaction_times: HashMap::new(),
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

            let raw_streamed = all_streamed.borrow();
            let total = raw_streamed.len();
            let stream_has_more = total >= 100;
            let raw_floor = raw_streamed
                .iter()
                .map(|e| e.created_at.as_secs())
                .min()
                .map(|ts| ts.saturating_sub(1));
            {
                let mut data_map = tab_data.read().clone();
                let entry = data_map.entry(tab_for_relay.clone()).or_default();
                if let Some(floor) = raw_floor {
                    entry.oldest_timestamp = Some(
                        entry
                            .oldest_timestamp
                            .map(|prev| prev.min(floor))
                            .unwrap_or(floor),
                    );
                }
                entry.has_more = stream_has_more;
                entry.loaded = true;

                // Share the Kind-1 / Kind-1111 stream from `Posts` into `Replies`
                // so switching Posts → Replies paints immediately without a duplicate REQ.
                if matches!(tab_for_relay, ProfileTab::Posts)
                    && !data_map
                        .get(&ProfileTab::Replies)
                        .is_some_and(|d| d.loaded)
                {
                    let mut shared_replies =
                        process_tab_events(raw_streamed.clone(), &ProfileTab::Replies);
                    shared_replies.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                    let mut seen_reply_ids = HashSet::new();
                    shared_replies.retain(|e| seen_reply_ids.insert(e.id));
                    if !shared_replies.is_empty() || !stream_has_more {
                        data_map.insert(
                            ProfileTab::Replies,
                            TabData {
                                events: Rc::new(shared_replies),
                                reaction_times: HashMap::new(),
                                oldest_timestamp: raw_floor,
                                has_more: stream_has_more,
                                loaded: true,
                            },
                        );
                    }
                }
                tab_data.set(data_map);
            }
            set_has_more_if_active(
                active_tab,
                &tab_for_relay,
                current_tab_has_more,
                stream_has_more,
            );
            log::info!(
                "Phase 2 stream: received {} events for {:?} (has_more: {})",
                total,
                tab_for_relay,
                stream_has_more
            );

            let events_for_prefetch = expand_events_for_prefetch(&raw_streamed);
            drop(raw_streamed);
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
    active_tab: Signal<ProfileTab>,
    until: Option<u64>,
    request_id: StaleGuard,
    mut tab_data: Signal<HashMap<ProfileTab, TabData>>,
    mut loading_events: Signal<bool>,
    current_tab_has_more: Signal<bool>,
    mut post_count: Signal<usize>,
) {
    if matches!(tab, ProfileTab::Relays | ProfileTab::Packs) {
        return;
    }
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
                let outcome_events_for_post = outcome.events.clone();
                tab_data.with_mut(|data_map| {
                    if let Some(data) = data_map.get_mut(&tab) {
                        let appended = if matches!(tab, ProfileTab::Likes) {
                            let (merged, times, added) = merge_likes_preserving_order(
                                &data.events,
                                &data.reaction_times,
                                outcome.events,
                                outcome.reaction_times,
                            );
                            data.events = Rc::new(merged);
                            data.reaction_times = times;
                            added
                        } else {
                            let (mut merged, added) =
                                merge_page_events(data.events.to_vec(), outcome.events);
                            if matches!(tab, ProfileTab::Articles) {
                                merged = dedupe_articles_by_address(merged);
                                merged.sort_compact_by_key(|e| std::cmp::Reverse(get_published_at(e)));
                            } else if matches!(tab, ProfileTab::Events) {
                                merged = dedupe_articles_by_address(merged);
                                crate::stores::calendar_store::cache_calendar_events(&merged);
                                merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                            }
                            data.events = Rc::new(merged);
                            added
                        };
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
                    }
                });
                if let Some(count) = post_count_next {
                    post_count.set(count);
                }
                if let Some(val) = has_more_next {
                    set_has_more_if_active(active_tab, &tab, current_tab_has_more, val);
                }
                spawn_profile_repost_hydration(&outcome_events_for_post);
                let events_for_prefetch = expand_events_for_prefetch(&outcome_events_for_post);
                spawn(async move {
                    prefetch_author_metadata(&events_for_prefetch).await;
                });
            }
            Err(e) => {
                if rid.current() != current_id {
                    return;
                }
                log::error!("Failed to load more events: {}", e);
                set_has_more_if_active(active_tab, &tab, current_tab_has_more, false);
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
