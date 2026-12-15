use crate::hooks::use_stale_guard::StaleGuard;
use crate::routes::home::feed_epoch::buffer_live_event;
use crate::routes::home::feed_loaders::feed_kinds;
use crate::routes::home::types::FeedType;
use crate::stores::subscription_manager::{on_event, spawn_stream_listener, stale_check, sub_filter};
use crate::stores::{auth_store, nostr_client, subscription_manager};
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, Kind, PublicKey, Timestamp};
use std::rc::Rc;

/// Clamp for live-subscription `since` values (global + follows paths).
const GLOBAL_LIVE_SINCE_CLAMP_SECS: u64 = 600;

/// Realtime `since` fallback for the "feed not Loaded yet" case.
pub(super) fn realtime_since_floor() -> Timestamp {
    let now_secs = Timestamp::now().as_secs();
    let floor = crate::stores::eose_tracker::EoseTracker::get_min_since()
        .map(|secs| secs.max(now_secs.saturating_sub(GLOBAL_LIVE_SINCE_CLAMP_SECS)))
        .unwrap_or(now_secs);
    Timestamp::from(floor)
}

/// Holder-scoped cursor key for a Home feed surface so re-entering a feed
/// resumes from its own per-relay EOSE watermark without cross-feed poisoning.
fn home_cursor_holder(feed_type: &FeedType) -> String {
    match feed_type {
        FeedType::Following => "home:following".to_string(),
        FeedType::FollowingWithReplies => "home:following_replies".to_string(),
        FeedType::Global => "home:global".to_string(),
        FeedType::PeopleList(list) => format!("home:list:{}", list.identifier),
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => {
            format!("home:relay:{}", feed_type.relay_urls().join(","))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_home_realtime_session(
    current_feed_type: FeedType,
    since_timestamp: Timestamp,
    rt_stale: StaleGuard,
    rt_token: u64,
    pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    mut subscription_ids: Signal<Vec<nostr::message::SubscriptionId>>,
    mut realtime_guards: Signal<Vec<subscription_manager::SpawnedSubscription>>,
    mut relay_feed_sub_id: Signal<Option<nostr::message::SubscriptionId>>,
    mut relay_feed_ephemeral_urls: Signal<Vec<String>>,
) {
    crate::platform::spawn::spawn_catch_unwind("home_feed", async move {
        let holder_id = home_cursor_holder(&current_feed_type);
        if current_feed_type.is_relay_feed() {
            let urls = current_feed_type.relay_urls();
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let holder_since = crate::stores::subscription_coordinator::holder_since_for_client(
                &holder_id, &client,
            )
            .await
            .map(|ts| ts.saturating_sub(120))
            .unwrap_or(0);
            let effective_since = Timestamp::from(since_timestamp.as_secs().max(holder_since));
            let members: std::collections::HashSet<nostr::types::url::RelayUrl> =
                client.relays().all().await.into_keys().collect();
            let diff = crate::stores::relay::room_relays::diff_pool_membership(&urls, &members);
            let mut newly_added: Vec<String> = Vec::with_capacity(diff.to_add.len());
            for relay_url in &diff.to_add {
                match client
                    .add_relay(relay_url.clone())
                    .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                    .await
                {
                    Ok(true) => newly_added.push(relay_url.to_string()),
                    Ok(false) => {}
                    Err(e) => {
                        log::warn!("Could not add relay feed relay {}: {}", relay_url, e)
                    }
                }
            }
            for relay_url in &diff.targets {
                let _ = client.connect_relay(relay_url.clone()).await;
            }
            if rt_stale.is_stale(rt_token) {
                for url in &newly_added {
                    let _ = client.remove_relay(url.as_str()).force().await;
                }
                return;
            }
            let parsed_urls = diff.targets;
            let filter = Filter::new().kinds(feed_kinds()).since(effective_since);
            let sub_targets: Vec<_> = parsed_urls
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            let pending = pending_posts;
            let fstate = feed_state;
            let stale_guard = rt_stale;
            let stale_token = rt_token;
            match subscription_manager::spawn_subscription(
                client.clone(),
                subscription_manager::SubTarget::Targeted(sub_targets),
                None,
                #[allow(clippy::arc_with_non_send_sync)]
                std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                    stale_guard.is_stale(stale_token)
                }))),
                #[allow(clippy::arc_with_non_send_sync)]
                std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                    move |event: &nostr::event::Event| {
                        buffer_live_event(
                            event,
                            crate::feeds::classify::FeedRules::BROADCAST,
                            pending,
                            fstate,
                            stale_guard,
                            stale_token,
                        )
                    },
                ))),
            )
            .await
            {
                Ok(sub) => {
                    if rt_stale.is_stale(rt_token) {
                        log::debug!(
                            "Relay feed subscription became stale before registration; closing {:?}",
                            sub.sub_id()
                        );
                        sub.shutdown().await;
                        for url in &newly_added {
                            let _ = client.remove_relay(url.as_str()).force().await;
                        }
                        return;
                    }
                    log::info!(
                        "Relay feed real-time subscription: {:?}",
                        sub.sub_id()
                    );
                    crate::stores::subscription_coordinator::register_subscription_holder(
                        sub.sub_id(),
                        holder_id.clone(),
                    );
                    relay_feed_sub_id.set(Some(sub.sub_id().clone()));
                    relay_feed_ephemeral_urls
                        .write()
                        .extend(newly_added.iter().cloned());
                    subscription_ids.write().push(sub.sub_id().clone());
                    realtime_guards.write().push(sub);
                }
                Err(e) => {
                    log::error!("Failed to subscribe to relay feed: {}", e);
                    for url in &newly_added {
                        let _ = client.remove_relay(url.as_str()).force().await;
                    }
                }
            }
            return;
        }

        if matches!(current_feed_type, FeedType::Global) {
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let now_secs = Timestamp::now().as_secs();
            let holder_since = crate::stores::subscription_coordinator::holder_since_for_client(
                &holder_id, &client,
            )
            .await
            .map(|ts| ts.saturating_sub(120))
            .unwrap_or(0);
            let since_secs = since_timestamp
                .as_secs()
                .max(holder_since)
                .max(now_secs.saturating_sub(GLOBAL_LIVE_SINCE_CLAMP_SECS));
            let filter = Filter::new()
                .kinds(feed_kinds())
                .since(Timestamp::from(since_secs))
                .limit(0);
            let pending = pending_posts;
            let fstate = feed_state;
            let stale_guard = rt_stale;
            let stale_token = rt_token;
            match subscription_manager::spawn_subscription(
                client.clone(),
                subscription_manager::SubTarget::Auto(filter),
                None,
                #[allow(clippy::arc_with_non_send_sync)]
                std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                    stale_guard.is_stale(stale_token)
                }))),
                #[allow(clippy::arc_with_non_send_sync)]
                std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                    move |event: &nostr::event::Event| {
                        buffer_live_event(
                            event,
                            crate::feeds::classify::FeedRules::BROADCAST,
                            pending,
                            fstate,
                            stale_guard,
                            stale_token,
                        )
                    },
                ))),
            )
            .await
            {
                Ok(sub) => {
                    if rt_stale.is_stale(rt_token) {
                        log::debug!(
                            "Global feed subscription became stale before registration; closing {:?}",
                            sub.sub_id()
                        );
                        sub.shutdown().await;
                        return;
                    }
                    log::info!(
                        "Global feed real-time subscription: {:?}",
                        sub.sub_id()
                    );
                    crate::stores::subscription_coordinator::register_subscription_holder(
                        sub.sub_id(),
                        holder_id.clone(),
                    );
                    subscription_ids.write().push(sub.sub_id().clone());
                    realtime_guards.write().push(sub);
                }
                Err(e) => {
                    log::error!("Failed to subscribe to global feed: {}", e);
                }
            }
            return;
        }

        let authors: Vec<PublicKey> = match &current_feed_type {
            FeedType::PeopleList(list) => {
                match crate::utils::list_encryption::get_all_list_members(&list.event).await {
                    Ok(members) if !members.is_empty() => members,
                    Ok(_) => {
                        log::info!(
                            "People list '{}' has no members to subscribe to for real-time updates",
                            list.name
                        );
                        return;
                    }
                    Err(e) => {
                        log::error!(
                            "Failed to extract people list '{}' members for real-time subscription: {}",
                            list.name,
                            e
                        );
                        return;
                    }
                }
            }
            _ => {
                let pubkey_str = match auth_store::get_pubkey() {
                    Some(pk) => pk,
                    None => return,
                };
                let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
                    Ok(c) => c,
                    Err(e) => {
                        log::error!(
                            "Failed to fetch contacts for real-time subscription: {}",
                            e
                        );
                        return;
                    }
                };
                if contacts.is_empty() {
                    log::info!("No contacts to subscribe to for real-time updates");
                    return;
                }
                contacts
                    .iter()
                    .filter_map(|contact| PublicKey::parse(contact).ok())
                    .collect()
            }
        };
        if authors.is_empty() {
            return;
        }
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => return,
        };
        let holder_since = crate::stores::subscription_coordinator::holder_since_for_client(
            &holder_id, &client,
        )
        .await
        .map(|ts| ts.saturating_sub(120))
        .unwrap_or(0);
        let effective_since = Timestamp::from(since_timestamp.as_secs().max(holder_since));
        const BATCH_SIZE: usize = 50;
        const BATCH_DELAY_MS: u32 = 100;
        let total_authors = authors.len();
        let num_batches = total_authors.div_ceil(BATCH_SIZE);
        log::info!(
            "Starting batched real-time subscription for {} authors in {} batches using gossip",
            total_authors,
            num_batches
        );

        #[cfg(feature = "native")]
        if !rt_stale.is_stale(rt_token) {
            let ndb_filter = Filter::new()
                .kinds(vec![Kind::TextNote, Kind::Repost, Kind::Comment])
                .authors(authors.clone())
                .since(since_timestamp)
                .limit(0);
            let filter_jsons =
                crate::stores::ndb::queries::sdk_filters_to_ndb_jsons(&[ndb_filter]);
            if let Err(e) = crate::stores::ndb::subscriptions::subscribe(
                crate::stores::ndb::subscriptions::SubKey::FollowingFeed,
                filter_jsons,
            )
            .await
            {
                log::warn!("NDB subscription failed: {}", e);
            } else {
                log::info!("NDB subscription active for following feed");
            }
        }

        let ftype = current_feed_type.clone();
        spawn_stream_listener(
            client.clone(),
            stale_check(move || rt_stale.is_stale(rt_token)),
            sub_filter(move |sub_id: &nostr::message::SubscriptionId| {
                subscription_ids.read().contains(sub_id)
            }),
            on_event(move |event: &nostr::event::Event| {
                buffer_live_event(
                    event,
                    ftype.feed_rules(),
                    pending_posts,
                    feed_state,
                    rt_stale,
                    rt_token,
                )
            }),
        );

        let mut gossip_exhausted = false;
        for (batch_idx, author_batch) in authors.chunks(BATCH_SIZE).enumerate() {
            if rt_stale.is_stale(rt_token) {
                log::debug!(
                    "home_follows: stale before batch {}/{}; aborting remaining batches",
                    batch_idx + 1,
                    num_batches
                );
                break;
            }
            let batch_authors = author_batch.to_vec();
            let client = client.clone();
            let batch_num = batch_idx + 1;
            if batch_idx > 0 {
                // Constant inter-batch pacing (linear O(N), not quadratic O(N^2)).
                crate::platform::timer::sleep_ms(BATCH_DELAY_MS).await;
            }
            let filter = Filter::new()
                .kinds(vec![Kind::TextNote, Kind::Repost, Kind::Comment])
                .authors(batch_authors.clone())
                .since(effective_since)
                .limit(0);
            log::info!(
                "Subscribing to batch {}/{} ({} authors){}",
                batch_num,
                num_batches,
                batch_authors.len(),
                if gossip_exhausted {
                    " [connected-relay fallback]"
                } else {
                    ""
                }
            );

            let gossip_result = if !gossip_exhausted {
                match crate::stores::subscription_manager::subscribe_target(
                    &client,
                    crate::stores::subscription_manager::SubTarget::Auto(filter.clone()),
                    None,
                )
                .await
                {
                    ok @ Ok(_) => Some(ok),
                    Err(e) => {
                        if e.kind() == nostr_sdk::error::ErrorKind::LimitExceeded {
                            log::warn!(
                                "Batch {}/{} hit relay pool cap; switching remaining batches to connected relays",
                                batch_num,
                                num_batches
                            );
                            gossip_exhausted = true;
                            None
                        } else if e.kind() == nostr_sdk::error::ErrorKind::NotFound {
                            log::warn!(
                                "Batch {}/{} relay removed from pool mid-build; switching batch to connected relays: {}",
                                batch_num,
                                num_batches,
                                e
                            );
                            None
                        } else {
                            log::error!(
                                "Failed to subscribe batch {}/{}: {}",
                                batch_num,
                                num_batches,
                                e
                            );
                            continue;
                        }
                    }
                }
            } else {
                None
            };

            let result = match gossip_result {
                Some(ok) => ok,
                None => {
                    let connected: Vec<nostr::types::url::RelayUrl> = client
                        .relays()
                        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
                        .await
                        .into_keys()
                        .collect();
                    if connected.is_empty() {
                        log::warn!(
                            "Batch {}/{} fallback skipped: no connected read relays",
                            batch_num,
                            num_batches
                        );
                        continue;
                    }
                    let fallback_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> =
                        connected
                            .into_iter()
                            .map(|u| (u, vec![filter.clone()]))
                            .collect();
                    subscription_manager::subscribe_target(
                        &client,
                        subscription_manager::SubTarget::Targeted(fallback_targets),
                        None,
                    )
                    .await
                }
            };

            match result {
                Ok(output) => {
                    let subscription_id = output.value;
                    if rt_stale.is_stale(rt_token) {
                        log::debug!(
                            "home_follows: stale after batch {}/{} subscribe; closing {:?}",
                            batch_num,
                            num_batches,
                            subscription_id
                        );
                        let _ = client.unsubscribe(&subscription_id).await;
                        break;
                    }
                    log::info!(
                        "Batch {}/{} subscribed: {:?}",
                        batch_num,
                        num_batches,
                        subscription_id
                    );
                    crate::stores::subscription_coordinator::register_subscription_holder(
                        &subscription_id,
                        holder_id.clone(),
                    );
                    subscription_ids.write().push(subscription_id);
                }
                Err(e) => {
                    log::error!(
                        "Failed to subscribe batch {}/{}: {}",
                        batch_num,
                        num_batches,
                        e
                    );
                }
            }
        }
    });
}
