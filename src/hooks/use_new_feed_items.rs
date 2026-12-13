//! Live arrival counter for a paginated feed: opens a `since(stamp)`
//! subscription once the first page settles, counts matching arrivals that are
//! not already listed (capped at 99), and refreshes the feed when `show` runs.

use crate::hooks::use_paginated_feed::PaginatedFeed;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::{auth_store, nostr_client, subscription_manager};
use dioxus::prelude::*;
use nostr::message::SubscriptionId;
use nostr_sdk::prelude::{Event, Filter, PublicKey, Timestamp};
use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) const MAX_ARRIVAL_COUNT: usize = 99;
const FOLLOWING_BATCH_SIZE: usize = 50;
const FOLLOWING_BATCH_DELAY_MS: u32 = 100;

/// Read-only count of unseen arrivals and the callback that refreshes the feed.
pub struct NewFeedItems {
    pub count: ReadSignal<usize>,
    pub show: Callback<()>,
    #[cfg(test)]
    pub(crate) stamp: Signal<u64>,
    #[cfg(test)]
    pub(crate) subscribed: Signal<bool>,
    #[cfg(test)]
    pub(crate) simulate_event: Callback<Event>,
}

/// Filter shape for [`use_new_feed_items`].
#[derive(Clone, Debug, PartialEq)]
pub enum LiveSubscriptionFilter {
    /// Pool-auto subscription on connected READ relays.
    Global(Filter),
    /// Batched author subscription (`50` authors per REQ via `spawn_stream_listener`).
    Following { base: Filter, authors: Vec<PublicKey> },
}

/// Pure arrival-counting state machine (deduped against already-shown keys and
/// prior arrivals, bounded at `MAX_ARRIVAL_COUNT`).
pub(crate) struct ArrivalCounter<K: Eq + Hash> {
    stamp: u64,
    seen: HashSet<K>,
    count: usize,
}

impl<K: Eq + Hash> ArrivalCounter<K> {
    pub(crate) fn new(stamp: u64) -> Self {
        Self {
            stamp,
            seen: HashSet::new(),
            count: 0,
        }
    }

    pub(crate) fn reset(&mut self, stamp: u64) {
        self.stamp = stamp;
        self.seen.clear();
        self.count = 0;
    }

    pub(crate) fn count(&self) -> usize {
        self.count
    }

    pub(crate) fn observe(
        &mut self,
        created_at: u64,
        key: K,
        accepted: bool,
        shown_keys: &HashSet<K>,
    ) -> bool {
        if self.count >= MAX_ARRIVAL_COUNT {
            return false;
        }
        if created_at <= self.stamp || !accepted {
            return false;
        }
        if shown_keys.contains(&key) || !self.seen.insert(key) {
            return false;
        }
        self.count += 1;
        true
    }
}

type ItemKeySlot<K> = Rc<RefCell<Option<Box<dyn Fn(&Event) -> K>>>>;
type AcceptSlot = Rc<RefCell<Option<Box<dyn Fn(&Event) -> bool>>>>;
type FollowingBatchState = Option<(u64, Arc<nostr_sdk::client::Client>, Vec<SubscriptionId>)>;

/// Record a newly opened Following batch `sub_id` in the active teardown slot
/// immediately so a mid-loop component unmount still unsubscribes it in
/// `use_drop` (Dioxus drops component-scoped `spawn` tasks before `use_drop`).
fn record_following_sub_id(
    slot: &RefCell<FollowingBatchState>,
    token: u64,
    sub_id: SubscriptionId,
) -> bool {
    if let Some((active_token, _, ids)) = slot.borrow_mut().as_mut() {
        if *active_token == token {
            ids.push(sub_id);
            return true;
        }
    }
    false
}

/// Watch for newly published events matching `filter` after `feed`'s first page
/// has settled.
///
/// Resets and re-arms whenever `filter`, `key`, `feed`'s settled state or
/// `list_generation`, the signed-in account, `client_generation()`, or `show`
/// moves. `item_key` and `accept` refresh on every render so tab/feed changes
/// never run mount-time closures.
pub fn use_new_feed_items<K: Eq + Hash + 'static>(
    feed: &PaginatedFeed<Event>,
    filter: Option<LiveSubscriptionFilter>,
    key: impl PartialEq + Clone + 'static,
    item_key: impl Fn(&Event) -> K + 'static,
    accept: impl Fn(&Event) -> bool + 'static,
) -> NewFeedItems {
    let count_sig = use_signal(|| 0usize);
    #[cfg(test)]
    let stamp_sig = use_signal(|| 0u64);
    #[cfg(test)]
    let subscribed_sig = use_signal(|| false);

    let counter: Rc<RefCell<ArrivalCounter<K>>> =
        use_hook(|| Rc::new(RefCell::new(ArrivalCounter::new(0))));
    let item_key_slot: ItemKeySlot<K> = use_hook(|| Rc::new(RefCell::new(None)));
    *item_key_slot.borrow_mut() = Some(Box::new(item_key));
    let accept_slot: AcceptSlot = use_hook(|| Rc::new(RefCell::new(None)));
    *accept_slot.borrow_mut() = Some(Box::new(accept));

    let stale = use_stale_guard();
    let show_guard = use_stale_guard();

    let active_global: Rc<RefCell<Option<subscription_manager::SpawnedSubscription>>> =
        use_hook(|| Rc::new(RefCell::new(None)));
    let active_following: Rc<RefCell<FollowingBatchState>> =
        use_hook(|| Rc::new(RefCell::new(None)));

    let settled = *feed.settled.read();
    let list_gen = feed.list_generation.track();
    let account = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default();
    let _client_watch = nostr_client::NOSTR_CLIENT.read().is_some();
    let client_gen = nostr_client::client_generation();
    let show_bump = show_guard.track();

    let feed_items = feed.items;
    let feed_refresh = feed.refresh;

    {
        let counter = counter.clone();
        let item_key_slot = item_key_slot.clone();
        let accept_slot = accept_slot.clone();
        let active_global = active_global.clone();
        let active_following = active_following.clone();
        use_effect(use_reactive(
            (
                &filter,
                &key,
                &settled,
                &list_gen,
                &account,
                &client_gen,
                &show_bump,
            ),
            move |(filter, _key, settled, _list_gen, _account, _client_gen, _show_bump)| {
                let token = stale.bump();
                let mut count_sig = count_sig;

                let old_global = active_global.borrow_mut().take();
                let old_following = active_following.borrow_mut().take();
                if old_global.is_some() || old_following.is_some() {
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "new_feed_items_rearm_cleanup",
                        async move {
                            if let Some(guard) = old_global {
                                guard.shutdown().await;
                            }
                            if let Some((_, client, sub_ids)) = old_following {
                                subscription_manager::unsubscribe_all(&client, &sub_ids).await;
                            }
                        },
                    );
                }

                let stamp = crate::platform::timestamp::now_secs();
                counter.borrow_mut().reset(stamp);
                count_sig.set(0);

                let Some(filter) = filter.filter(|_| settled) else {
                    #[cfg(test)]
                    {
                        let mut subscribed_sig = subscribed_sig;
                        subscribed_sig.set(false);
                    }
                    return;
                };

                #[cfg(test)]
                {
                    let mut stamp_sig = stamp_sig;
                    let mut subscribed_sig = subscribed_sig;
                    stamp_sig.set(stamp);
                    subscribed_sig.set(true);
                }

                let Some(client) = nostr_client::get_client() else {
                    return;
                };

                let counter_ev = counter.clone();
                let item_key_ev = item_key_slot.clone();
                let accept_ev = accept_slot.clone();
                let handle_event = move |event: &Event| {
                    if stale.is_stale(token) {
                        return;
                    }
                    let accepted = accept_ev.borrow().as_ref().is_some_and(|f| f(event));
                    if !accepted {
                        return;
                    }
                    let (ev_key, shown) = {
                        let ik = item_key_ev.borrow();
                        let Some(f) = ik.as_ref() else {
                            return;
                        };
                        let key = f(event);
                        let shown: HashSet<K> =
                            feed_items.peek().iter().map(f).collect();
                        (key, shown)
                    };
                    let changed = counter_ev.borrow_mut().observe(
                        event.created_at.as_secs(),
                        ev_key,
                        true,
                        &shown,
                    );
                    if changed {
                        let new_count = counter_ev.borrow().count();
                        let mut count_sig = count_sig;
                        count_sig.set(new_count);
                    }
                };

                match filter {
                    LiveSubscriptionFilter::Global(base) => {
                        let sub_filter = base.since(Timestamp::from(stamp)).limit(0);
                        let active_global = active_global.clone();
                        spawn(async move {
                            match subscription_manager::spawn_subscription(
                                client,
                                subscription_manager::SubTarget::Auto(sub_filter),
                                None,
                                subscription_manager::stale_check(move || stale.is_stale(token)),
                                subscription_manager::on_event(handle_event),
                            )
                            .await
                            {
                                Ok(guard) => {
                                    if stale.is_stale(token) {
                                        guard.shutdown().await;
                                        return;
                                    }
                                    let prev = active_global.borrow_mut().replace(guard);
                                    if let Some(prev) = prev {
                                        prev.shutdown().await;
                                    }
                                }
                                Err(e) => {
                                    log::debug!("use_new_feed_items(Global): subscribe failed: {e}");
                                }
                            }
                        });
                    }
                    LiveSubscriptionFilter::Following { base, authors } => {
                        if authors.is_empty() {
                            return;
                        }
                        // Install the teardown bucket before the first await so
                        // every `sub_id` pushed below is unsubscribed on unmount
                        // even if Dioxus cancels this `spawn` task mid-loop.
                        *active_following.borrow_mut() = Some((token, client.clone(), Vec::new()));
                        let active_following = active_following.clone();
                        let run_sub_ids: Rc<RefCell<HashSet<SubscriptionId>>> =
                            Rc::new(RefCell::new(HashSet::new()));
                        let run_sub_ids_filter = run_sub_ids.clone();
                        spawn(async move {
                            subscription_manager::spawn_stream_listener(
                                client.clone(),
                                subscription_manager::stale_check(move || stale.is_stale(token)),
                                subscription_manager::sub_filter(move |sub_id: &SubscriptionId| {
                                    run_sub_ids_filter.borrow().contains(sub_id)
                                }),
                                subscription_manager::on_event(handle_event),
                            );

                            let mut gossip_exhausted = false;

                            for (batch_idx, author_batch) in
                                authors.chunks(FOLLOWING_BATCH_SIZE).enumerate()
                            {
                                if stale.is_stale(token) {
                                    break;
                                }
                                if batch_idx > 0 {
                                    crate::platform::timer::sleep_ms(FOLLOWING_BATCH_DELAY_MS)
                                        .await;
                                    if stale.is_stale(token) {
                                        break;
                                    }
                                }
                                let batch_filter = base
                                    .clone()
                                    .authors(author_batch.to_vec())
                                    .since(Timestamp::from(stamp))
                                    .limit(0);

                                let gossip_result = if !gossip_exhausted {
                                    match subscription_manager::subscribe_target(
                                        &client,
                                        subscription_manager::SubTarget::Auto(batch_filter.clone()),
                                        None,
                                    )
                                    .await
                                    {
                                        ok @ Ok(_) => Some(ok),
                                        Err(e) => {
                                            if e.kind()
                                                == nostr_sdk::error::ErrorKind::LimitExceeded
                                            {
                                                gossip_exhausted = true;
                                                None
                                            } else if e.kind()
                                                == nostr_sdk::error::ErrorKind::NotFound
                                            {
                                                None
                                            } else {
                                                log::debug!(
                                                    "use_new_feed_items(Following): batch {} failed: {e}",
                                                    batch_idx + 1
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
                                            .with_capabilities(
                                                nostr_sdk::relay::RelayCapabilities::READ,
                                            )
                                            .await
                                            .into_keys()
                                            .collect();
                                        if connected.is_empty() {
                                            continue;
                                        }
                                        let targets: Vec<_> = connected
                                            .into_iter()
                                            .map(|u| (u, vec![batch_filter.clone()]))
                                            .collect();
                                        subscription_manager::subscribe_target(
                                            &client,
                                            subscription_manager::SubTarget::Targeted(targets),
                                            None,
                                        )
                                        .await
                                    }
                                };

                                match result {
                                    Ok(output) => {
                                        let sub_id = output.value;
                                        if stale.is_stale(token) {
                                            let client_unsub = client.clone();
                                            crate::platform::spawn::spawn_forever_catch_unwind(
                                                "new_feed_items_stale_unsub",
                                                async move {
                                                    subscription_manager::unsubscribe(
                                                        &client_unsub,
                                                        &sub_id,
                                                    )
                                                    .await;
                                                },
                                            );
                                            break;
                                        }
                                        run_sub_ids.borrow_mut().insert(sub_id.clone());
                                        if !record_following_sub_id(
                                            &active_following,
                                            token,
                                            sub_id.clone(),
                                        ) {
                                            let client_unsub = client.clone();
                                            crate::platform::spawn::spawn_forever_catch_unwind(
                                                "new_feed_items_orphan_unsub",
                                                async move {
                                                    subscription_manager::unsubscribe(
                                                        &client_unsub,
                                                        &sub_id,
                                                    )
                                                    .await;
                                                },
                                            );
                                            break;
                                        }
                                    }
                                    Err(e) => {
                                        log::debug!(
                                            "use_new_feed_items(Following): fallback batch {} failed: {e}",
                                            batch_idx + 1
                                        );
                                    }
                                }
                            }
                        });
                    }
                }
            },
        ));
    }

    {
        let active_global = active_global.clone();
        let active_following = active_following.clone();
        use_drop(move || {
            stale.bump();
            let global_guard = active_global.borrow_mut().take();
            let following_batch = active_following.borrow_mut().take();
            if global_guard.is_some() || following_batch.is_some() {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "new_feed_items_cleanup",
                    async move {
                        if let Some(guard) = global_guard {
                            guard.shutdown().await;
                        }
                        if let Some((_, client, sub_ids)) = following_batch {
                            if !sub_ids.is_empty() {
                                subscription_manager::unsubscribe_all(&client, &sub_ids).await;
                            }
                        }
                    },
                );
            }
        });
    }

    let counter_for_show = counter.clone();
    let show = use_callback(move |()| {
        let mut count_sig = count_sig;
        let new_stamp = crate::platform::timestamp::now_secs();
        counter_for_show.borrow_mut().reset(new_stamp);
        count_sig.set(0);
        show_guard.bump();
        feed_refresh.call(());
    });

    #[cfg(test)]
    let simulate_event = {
        let counter = counter.clone();
        let item_key_slot = item_key_slot.clone();
        let accept_slot = accept_slot.clone();
        use_callback(move |event: Event| {
            let accepted = accept_slot.borrow().as_ref().is_some_and(|f| f(&event));
            if !accepted {
                return;
            }
            let (ev_key, shown) = {
                let ik = item_key_slot.borrow();
                let Some(f) = ik.as_ref() else {
                    return;
                };
                let key = f(&event);
                let shown: HashSet<K> = feed_items.peek().iter().map(f).collect();
                (key, shown)
            };
            if counter
                .borrow_mut()
                .observe(event.created_at.as_secs(), ev_key, true, &shown)
            {
                let mut count_sig = count_sig;
                count_sig.set(counter.borrow().count());
            }
        })
    };

    NewFeedItems {
        count: ReadSignal::from(count_sig),
        show,
        #[cfg(test)]
        stamp: stamp_sig,
        #[cfg(test)]
        subscribed: subscribed_sig,
        #[cfg(test)]
        simulate_event,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{use_paginated_feed, FeedPage, Paint};
    use crate::stores::relay;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Kind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    static NEW_ITEMS_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn drive_until(vdom: &mut VirtualDom, mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..250 {
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
            if done() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        vdom.process_events();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
        done()
    }

    fn reset_globals() {
        *nostr_client::CLIENT_INITIALIZED.write() = true;
        *nostr_client::HAS_SIGNER.write() = false;
        *relay::USER_RELAYS_APPLIED.write() = true;
        *auth_store::AUTH_STATE.write() = auth_store::AuthState::default();
    }

    /// N1: `ArrivalCounter` enforces `created_at > stamp`, `accept`, dedup
    /// against `shown_keys` and prior arrivals, reset, and the 99 cap.
    #[test]
    fn n1_arrival_counter_rules() {
        let mut counter = ArrivalCounter::<u32>::new(1_000);
        let shown: HashSet<u32> = HashSet::from([10]);

        // Equal or older than stamp do not count.
        assert!(!counter.observe(1_000, 1, true, &shown));
        assert!(!counter.observe(999, 2, true, &shown));
        assert_eq!(counter.count(), 0);

        // Rejected by accept does not count.
        assert!(!counter.observe(1_001, 3, false, &shown));
        assert_eq!(counter.count(), 0);

        // Already in shown_keys does not count.
        assert!(!counter.observe(1_001, 10, true, &shown));
        assert_eq!(counter.count(), 0);

        // Strictly newer, accepted, unique key increments count.
        assert!(counter.observe(1_001, 11, true, &shown));
        assert_eq!(counter.count(), 1);

        // Repeated key does not count again.
        assert!(!counter.observe(1_002, 11, true, &shown));
        assert_eq!(counter.count(), 1);

        // Count caps at 99.
        for k in 100..250u32 {
            counter.observe(1_005, k, true, &shown);
        }
        assert_eq!(counter.count(), MAX_ARRIVAL_COUNT);

        // Reset empties the counter and sets the new stamp.
        counter.reset(2_000);
        assert_eq!(counter.count(), 0);
        assert!(!counter.observe(2_000, 11, true, &shown));
        assert!(counter.observe(2_001, 11, true, &shown));
        assert_eq!(counter.count(), 1);
    }

    /// N2: Hook lifecycle — filter change resets count and takes a new `since`
    /// stamp, `!settled` tears down the subscription, and `show` zeroes the
    /// count, advances the stamp, and refreshes the feed.
    #[tokio::test]
    async fn n2_hook_lifecycle_reset_teardown_and_show() {
        let _guard = NEW_ITEMS_TEST_LOCK.lock().await;

        thread_local! {
            static TAB: RefCell<Option<Signal<u8>>> = const { RefCell::new(None) };
            static COUNT: RefCell<Option<ReadSignal<usize>>> = const { RefCell::new(None) };
            static STAMP: RefCell<Option<Signal<u64>>> = const { RefCell::new(None) };
            static SUBSCRIBED: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static FEED_LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static SIMULATE: RefCell<Option<Callback<Event>>> = const { RefCell::new(None) };
            static SHOW: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static FETCHES: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
            static GATE: RefCell<Option<Arc<tokio::sync::Notify>>> = const { RefCell::new(None) };
        }
        let fetches = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        FETCHES.with(|f| *f.borrow_mut() = Some(fetches.clone()));
        GATE.with(|g| *g.borrow_mut() = Some(gate.clone()));

        #[component]
        fn NewItemsApp() -> Element {
            let tab = use_signal(|| 0u8);
            TAB.with(|s| *s.borrow_mut() = Some(tab));
            let current_tab = *tab.read();
            let feed = use_paginated_feed(
                current_tab,
                || true,
                move |t: u8, _until, _paint: Paint<Event>| {
                    let fetches = FETCHES.with(|f| f.borrow().clone().unwrap());
                    let gate = GATE.with(|g| g.borrow().clone().unwrap());
                    async move {
                        let n = fetches.fetch_add(1, Ordering::SeqCst);
                        if t == 1 && n == 1 {
                            gate.notified().await;
                        }
                        Ok(FeedPage::ending_at(Vec::new(), |_| 0, Some(false)))
                    }
                },
                |e: &Event| e.id,
            );
            let live_filter = Some(LiveSubscriptionFilter::Global(
                Filter::new().kind(if current_tab == 0 {
                    Kind::Poll
                } else {
                    Kind::TextNote
                }),
            ));
            let new_items =
                use_new_feed_items(&feed, live_filter, current_tab, |e| e.id, |_| true);
            COUNT.with(|s| *s.borrow_mut() = Some(new_items.count));
            STAMP.with(|s| *s.borrow_mut() = Some(new_items.stamp));
            SUBSCRIBED.with(|s| *s.borrow_mut() = Some(new_items.subscribed));
            FEED_LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            SIMULATE.with(|s| *s.borrow_mut() = Some(new_items.simulate_event));
            SHOW.with(|s| *s.borrow_mut() = Some(new_items.show));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(NewItemsApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let count = || COUNT.with(|s| *s.borrow().unwrap().peek());
        let stamp = || STAMP.with(|s| *s.borrow().unwrap().peek());
        let subscribed = || SUBSCRIBED.with(|s| *s.borrow().unwrap().peek());
        let loading = || FEED_LOADING.with(|s| *s.borrow().unwrap().peek());

        // Settles after initial load -> subscribed with non-zero stamp.
        assert!(drive_until(&mut vdom, || !loading() && subscribed() && stamp() > 0).await);
        let initial_stamp = stamp();

        // Simulate arrival strictly after stamp -> count increments to 1.
        let keys = Keys::generate();
        let ev1 = EventBuilder::new(Kind::Poll, "new poll")
            .custom_created_at(Timestamp::from(initial_stamp + 10))
            .finalize(&keys)
            .unwrap();
        runtime.in_scope(ScopeId::ROOT, || {
            SIMULATE.with(|s| s.borrow().unwrap().call(ev1));
        });
        assert_eq!(count(), 1);

        // Switch tab -> feed becomes loading (!settled) -> subscription tears down & count resets to 0.
        runtime.in_scope(ScopeId::ROOT, || {
            TAB.with(|s| s.borrow().unwrap().set(1));
        });
        assert!(drive_until(&mut vdom, || loading() && !subscribed() && count() == 0).await);

        // Finish tab 1 load -> subscription re-arms with fresh stamp.
        gate.notify_one();
        assert!(drive_until(&mut vdom, || !loading() && subscribed() && stamp() >= initial_stamp).await);
        let tab1_stamp = stamp();

        // Deliver a new arrival -> count becomes 1, then press `show`:
        // count zeroes to 0, stamp is >= tab1_stamp, and feed refreshes.
        let ev2 = EventBuilder::new(Kind::TextNote, "new note")
            .custom_created_at(Timestamp::from(tab1_stamp + 10))
            .finalize(&keys)
            .unwrap();
        runtime.in_scope(ScopeId::ROOT, || {
            SIMULATE.with(|s| s.borrow().unwrap().call(ev2));
        });
        assert_eq!(count(), 1);

        let fetches_before_show = fetches.load(Ordering::SeqCst);
        runtime.in_scope(ScopeId::ROOT, || {
            SHOW.with(|s| s.borrow().unwrap().call(()));
        });
        assert_eq!(count(), 0);
        assert!(
            drive_until(&mut vdom, || {
                fetches.load(Ordering::SeqCst) > fetches_before_show && !loading() && subscribed()
            })
            .await
        );
        assert_eq!(count(), 0);
        assert!(stamp() >= tab1_stamp);
    }

    /// N3: `use_new_feed_items` stays unsubscribed while the feed is waiting on
    /// canonical readiness (before page 1 has started) and arms only once page 1
    /// settles.
    #[tokio::test]
    async fn n3_waits_for_first_page_settlement_before_subscribing() {
        let _guard = NEW_ITEMS_TEST_LOCK.lock().await;

        thread_local! {
            static SUBSCRIBED: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static SETTLED: RefCell<Option<ReadSignal<bool>>> = const { RefCell::new(None) };
        }

        #[component]
        fn PreReadyApp() -> Element {
            let feed = use_paginated_feed(
                "global",
                || true,
                move |_p, _until, _paint: Paint<Event>| async move {
                    Ok(FeedPage::ending_at(Vec::new(), |_| 0, Some(false)))
                },
                |e: &Event| e.id,
            );
            let live_filter = Some(LiveSubscriptionFilter::Global(
                Filter::new().kind(Kind::Poll),
            ));
            let new_items = use_new_feed_items(&feed, live_filter, "global", |e| e.id, |_| true);
            SUBSCRIBED.with(|s| *s.borrow_mut() = Some(new_items.subscribed));
            SETTLED.with(|s| *s.borrow_mut() = Some(feed.settled));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(PreReadyApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, || {
            reset_globals();
            *auth_store::AUTH_STATE.write() = auth_store::AuthState {
                pubkey: Some("pk-pre-ready".to_string()),
                is_authenticated: true,
                login_method: Some(auth_store::LoginMethod::PrivateKey),
            };
            *nostr_client::HAS_SIGNER.write() = false;
        });
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let subscribed = || SUBSCRIBED.with(|s| *s.borrow().unwrap().peek());
        let settled = || SETTLED.with(|s| *s.borrow().unwrap().peek());

        // Still waiting for signer: feed has not settled and live sub must NOT arm.
        for _ in 0..5 {
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!settled());
        assert!(!subscribed());

        // Signer lands -> first page loads and settles -> live sub arms.
        runtime.in_scope(ScopeId::ROOT, || {
            *nostr_client::HAS_SIGNER.write() = true;
        });
        assert!(drive_until(&mut vdom, || settled() && subscribed()).await);
    }

    /// N4: `record_following_sub_id` appends matching-token ids incrementally
    /// and rejects ids from a superseded token.
    #[test]
    fn n4_incremental_following_sub_id_recording() {
        let client = Arc::new(nostr_sdk::client::Client::default());
        let slot: RefCell<FollowingBatchState> =
            RefCell::new(Some((7, client, Vec::new())));

        let sub1 = SubscriptionId::new("batch-1");
        let sub2 = SubscriptionId::new("batch-2");
        let stale_sub = SubscriptionId::new("stale-batch");

        assert!(record_following_sub_id(&slot, 7, sub1.clone()));
        assert!(record_following_sub_id(&slot, 7, sub2.clone()));
        assert!(!record_following_sub_id(&slot, 6, stale_sub));

        let taken = slot.borrow_mut().take().expect("active slot");
        assert_eq!(taken.0, 7);
        assert_eq!(taken.2, vec![sub1, sub2]);
    }
}
