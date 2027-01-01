use crate::hooks::use_stale_guard::StaleGuard;
use crate::routes::home::feed_epoch::buffer_live_event;
use crate::routes::home::feed_loaders::{current_home_content_types, feed_kinds};
use crate::routes::home::types::FeedType;
use crate::stores::subscription_manager::{on_event, stale_check};
use crate::stores::{auth_store, nostr_client, subscription_manager};
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, PublicKey, Timestamp};
use std::rc::Rc;

/// Clamp for live-subscription `since` values (global + follows paths).
const GLOBAL_LIVE_SINCE_CLAMP_SECS: u64 = 600;

/// Realtime `since` fallback for the "feed not Loaded yet" case.
pub(super) fn realtime_since_floor() -> Timestamp {
    let now_secs = crate::platform::timestamp::now_secs();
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
        FeedType::Custom(def) => format!("home:custom:{}", def.id),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_home_realtime_session(
    current_feed_type: FeedType,
    open_wot_only: bool,
    since_timestamp: Timestamp,
    rt_stale: StaleGuard,
    rt_token: u64,
    pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    mut realtime_guards: Signal<Vec<subscription_manager::SpawnedSubscription>>,
    mut relay_feed_sub_id: Signal<Option<nostr::message::SubscriptionId>>,
    mut relay_feed_ephemeral_urls: Signal<Vec<String>>,
) {
    crate::platform::spawn::spawn_catch_unwind("home_feed", async move {
        let holder_id = home_cursor_holder(&current_feed_type);
        let dynamic_rules =
            current_feed_type.dynamic_rules_with_wot(current_home_content_types(), open_wot_only);
        if let FeedType::Custom(ref def) = current_feed_type {
            if def.is_dvm_only() {
                return;
            }
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let crate::feeds::planner::CustomFeedLiveTargets {
                targets,
                added_relays,
                resolved_hashtags,
            } = crate::feeds::planner::build_custom_feed_live_targets(
                &client,
                def,
                &holder_id,
                since_timestamp,
            )
            .await;
            if rt_stale.is_stale(rt_token) {
                crate::stores::relay::room_relays::cleanup_room_relays(&client, &added_relays)
                    .await;
                return;
            }
            if targets.is_empty() {
                crate::stores::relay::room_relays::cleanup_room_relays(&client, &added_relays)
                    .await;
                return;
            }
            let pending = pending_posts;
            let fstate = feed_state;
            let stale_guard = rt_stale;
            let stale_token = rt_token;
            let rules_for_cb =
                crate::feeds::classify::DynamicFeedRules::from_definition_and_hashtags(
                    def,
                    resolved_hashtags,
                );
            match subscription_manager::spawn_subscription_with_holder(
                client.clone(),
                subscription_manager::SubTarget::Targeted(targets),
                None,
                holder_id.clone(),
                stale_check(move || stale_guard.is_stale(stale_token)),
                on_event(move |event: &nostr::event::Event| {
                    buffer_live_event(
                        event,
                        &rules_for_cb,
                        pending,
                        fstate,
                        stale_guard,
                        stale_token,
                    )
                }),
            )
            .await
            {
                Ok(sub) => {
                    if rt_stale.is_stale(rt_token) {
                        sub.shutdown().await;
                        crate::stores::relay::room_relays::cleanup_room_relays(
                            &client,
                            &added_relays,
                        )
                        .await;
                        return;
                    }
                    let mut newly_tracked = Vec::new();
                    {
                        let mut guard = relay_feed_ephemeral_urls.write();
                        for url in &added_relays {
                            if !guard.contains(url) {
                                newly_tracked.push(url.clone());
                                guard.push(url.clone());
                            }
                        }
                    }
                    crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
                    realtime_guards.write().push(sub);
                }
                Err(e) => {
                    log::error!("Failed to subscribe custom feed '{}': {}", def.name, e);
                    crate::stores::relay::room_relays::cleanup_room_relays(&client, &added_relays)
                        .await;
                }
            }
            return;
        }
        if current_feed_type.is_relay_feed() {
            let urls = current_feed_type.relay_urls();
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let target_relay_set: std::collections::HashSet<nostr::types::url::RelayUrl> = urls
                .iter()
                .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
                .collect();
            let holder_since = crate::stores::subscription_coordinator::holder_since_for_relays(
                &holder_id,
                &target_relay_set,
            )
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
            let rules_for_cb = dynamic_rules.clone();
            match subscription_manager::spawn_subscription_with_holder(
                client.clone(),
                subscription_manager::SubTarget::Targeted(sub_targets),
                None,
                holder_id.clone(),
                stale_check(move || stale_guard.is_stale(stale_token)),
                on_event(move |event: &nostr::event::Event| {
                    buffer_live_event(
                        event,
                        &rules_for_cb,
                        pending,
                        fstate,
                        stale_guard,
                        stale_token,
                    )
                }),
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
                        crate::stores::relay::room_relays::cleanup_room_relays(
                            &client,
                            &newly_added,
                        )
                        .await;
                        return;
                    }
                    log::info!(
                        "Relay feed real-time subscription: {:?}",
                        sub.sub_id()
                    );
                    relay_feed_sub_id.set(Some(sub.sub_id().clone()));
                    let mut newly_tracked = Vec::new();
                    {
                        let mut guard = relay_feed_ephemeral_urls.write();
                        for url in &newly_added {
                            if !guard.contains(url) {
                                newly_tracked.push(url.clone());
                                guard.push(url.clone());
                            }
                        }
                    }
                    crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
                    realtime_guards.write().push(sub);
                }
                Err(e) => {
                    log::error!("Failed to subscribe to relay feed: {}", e);
                    crate::stores::relay::room_relays::cleanup_room_relays(&client, &newly_added)
                        .await;
                }
            }
            return;
        }

        if matches!(current_feed_type, FeedType::Global) {
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let now_secs = crate::platform::timestamp::now_secs();
            let holder_since =
                crate::stores::subscription_coordinator::holder_since_for_read_relays(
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
                .limit(50);
            let pending = pending_posts;
            let fstate = feed_state;
            let stale_guard = rt_stale;
            let stale_token = rt_token;
            let rules_for_cb = dynamic_rules.clone();
            match subscription_manager::spawn_subscription_with_holder(
                client.clone(),
                subscription_manager::SubTarget::Auto(filter),
                None,
                holder_id.clone(),
                stale_check(move || stale_guard.is_stale(stale_token)),
                on_event(move |event: &nostr::event::Event| {
                    buffer_live_event(
                        event,
                        &rules_for_cb,
                        pending,
                        fstate,
                        stale_guard,
                        stale_token,
                    )
                }),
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
        let is_primary_following = !matches!(current_feed_type, FeedType::PeopleList(_));
        log::info!(
            "Starting targeted outbox real-time subscription for {} authors",
            authors.len(),
        );

        #[cfg(feature = "native")]
        if !rt_stale.is_stale(rt_token) {
            let ndb_filter = Filter::new()
                .kinds(feed_kinds())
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

        // Drive Home realtime with the reactive outbox planner and true
        // per-relay EOSE cursors via `SubTarget::Targeted`, bypassing the
        // SDK's gossip `HashMap::extend` overwrite bug and avoiding global
        // cursor collapse across newly-connected relays.
        let plan = crate::stores::relay::coverage::plan_and_connect_outbox_relays(
            &client,
            &authors,
            is_primary_following,
        )
        .await;
        if rt_stale.is_stale(rt_token) {
            return;
        }
        // Cursored live filters omit `.limit(0)` so relays actually replay
        // posts missed between the recorded EOSE cursor and now.
        let per_relay_base: Vec<(nostr::types::url::RelayUrl, Filter)> = if !plan.relay_authors.is_empty() {
            plan.relay_authors
                .into_iter()
                .map(|(url, assigned)| {
                    (
                        url,
                        Filter::new()
                            .kinds(feed_kinds())
                            .authors(assigned),
                    )
                })
                .collect()
        } else {
            client
                .relays()
                .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
                .await
                .into_keys()
                .map(|url| {
                    (
                        url,
                        Filter::new()
                            .kinds(feed_kinds())
                            .authors(authors.clone()),
                    )
                })
                .collect()
        };

        // Pass `since_timestamp` strictly as the fallback for relays without
        // their own recorded EOSE cursor (each relay with a cursor keeps its
        // own `cursor_secs.saturating_sub(120)` without being dragged forward).
        let targets = crate::stores::sub_assembler::build_per_relay_cursored_targets(
            &holder_id,
            per_relay_base,
            Some(since_timestamp),
        );
        if targets.is_empty() {
            log::warn!("home_follows: no connected target relays available for realtime sub");
            return;
        }
        log::info!(
            "Subscribing Home realtime across {} targeted outbox/read relays ({} authors)",
            targets.len(),
            authors.len()
        );
        let rules_for_cb = dynamic_rules;
        match subscription_manager::spawn_subscription_with_holder(
            client.clone(),
            subscription_manager::SubTarget::Targeted(targets),
            None,
            holder_id.clone(),
            stale_check(move || rt_stale.is_stale(rt_token)),
            on_event(move |event: &nostr::event::Event| {
                buffer_live_event(
                    event,
                    &rules_for_cb,
                    pending_posts,
                    feed_state,
                    rt_stale,
                    rt_token,
                )
            }),
        )
        .await
        {
            Ok(sub) => {
                if rt_stale.is_stale(rt_token) {
                    log::debug!(
                        "home_follows: stale after targeted subscribe; closing {:?}",
                        sub.sub_id()
                    );
                    sub.shutdown().await;
                    return;
                }
                log::info!("Home realtime subscribed: {:?}", sub.sub_id());
                realtime_guards.write().push(sub);
            }
            Err(e) => {
                log::error!("Failed to subscribe Home realtime: {}", e);
            }
        }
    });
}
