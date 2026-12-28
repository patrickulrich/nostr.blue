//! Live arrival counter for any feed: opens a dispatcher-backed, outbox-routed
//! subscription once the first page settles, counts matching arrivals that are
//! not already listed (capped at 99), pauses automatically when the app is
//! backgrounded, and refreshes the feed when `show` runs.

use crate::hooks::use_paginated_feed::PaginatedFeed;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::stores::{auth_store, nostr_client, subscription_coordinator, subscription_manager};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, PublicKey, Timestamp};
use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::Hash;
use std::rc::Rc;

pub(crate) const MAX_ARRIVAL_COUNT: usize = 99;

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

/// Filter shape for [`use_new_feed_items`] and [`use_new_feed_items_typed`].
#[derive(Clone, Debug, PartialEq)]
pub enum LiveSubscriptionFilter {
    /// Pool-auto subscription on connected READ relays.
    Global(Filter),
    /// Reactive outbox subscription routed via `plan_and_connect_outbox_relays`
    /// and per-relay EOSE cursors (`sub_assembler`).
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

    pub(crate) fn stamp(&self) -> u64 {
        self.stamp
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

type ItemKeySlot<T, K> = Rc<RefCell<Option<Box<dyn Fn(&T) -> K>>>>;
type EventKeySlot<K> = Rc<RefCell<Option<Box<dyn Fn(&Event) -> K>>>>;
type AcceptSlot = Rc<RefCell<Option<Box<dyn Fn(&Event) -> bool>>>>;
type ShownCache<K> = Rc<RefCell<(Option<u64>, HashSet<K>)>>;

/// Watch for newly published events matching `filter` after `feed`'s first page
/// has settled (convenience wrapper for `PaginatedFeed<Event>`).
pub fn use_new_feed_items<K: Eq + Hash + 'static>(
    feed: &PaginatedFeed<Event>,
    filter: Option<LiveSubscriptionFilter>,
    key: impl PartialEq + Clone + 'static,
    item_key: impl Fn(&Event) -> K + 'static,
    accept: impl Fn(&Event) -> bool + 'static,
) -> NewFeedItems {
    let key_fn = Rc::new(item_key);
    let key_fn_item = Rc::clone(&key_fn);
    let key_fn_event = key_fn;
    use_new_feed_items_typed(
        feed,
        filter,
        key,
        move |e: &Event| key_fn_item(e),
        move |e: &Event| key_fn_event(e),
        accept,
    )
}

/// Watch for newly published events matching `filter` for any typed
/// [`PaginatedFeed<T>`] (e.g., `Highlight`, `ZapGoalProgress`, `UnifiedEvent`).
pub fn use_new_feed_items_typed<T: 'static, K: Eq + Hash + 'static>(
    feed: &PaginatedFeed<T>,
    filter: Option<LiveSubscriptionFilter>,
    key: impl PartialEq + Clone + 'static,
    item_key: impl Fn(&T) -> K + 'static,
    event_key: impl Fn(&Event) -> K + 'static,
    accept: impl Fn(&Event) -> bool + 'static,
) -> NewFeedItems {
    use_new_feed_items_for_list(
        ReadSignal::from(feed.items),
        feed.settled,
        feed.list_generation,
        feed.refresh,
        filter,
        key,
        item_key,
        event_key,
        accept,
    )
}

/// Compute a deterministic holder ID from the live subscription filter shape
/// (`E11`) so remounting the same screen reuses its `RELAY_CURSORS` and
/// `ASSEMBLER` state instead of leaking random UUID keys and evicting active
/// holders.
fn deterministic_holder_id(filter: Option<&LiveSubscriptionFilter>) -> String {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match filter {
        None => "new_items:none".to_string(),
        Some(LiveSubscriptionFilter::Global(f)) => {
            if let Some(ref kinds) = f.kinds {
                let mut ks: Vec<u16> = kinds.iter().map(|k| k.as_u16()).collect();
                ks.sort_unstable();
                ks.hash(&mut hasher);
            }
            for (tag, vals) in &f.generic_tags {
                tag.to_string().hash(&mut hasher);
                for v in vals {
                    v.hash(&mut hasher);
                }
            }
            format!("new_items:global:{:016x}", hasher.finish())
        }
        Some(LiveSubscriptionFilter::Following { base, authors }) => {
            if let Some(ref kinds) = base.kinds {
                let mut ks: Vec<u16> = kinds.iter().map(|k| k.as_u16()).collect();
                ks.sort_unstable();
                ks.hash(&mut hasher);
            }
            let mut pks: Vec<[u8; 32]> = authors.iter().map(|p| p.to_bytes()).collect();
            pks.sort_unstable();
            pks.hash(&mut hasher);
            format!("new_items:following:{:016x}", hasher.finish())
        }
    }
}

/// Watch for newly published events matching `filter` for any custom/bespoke
/// feed backed by `(items, settled, list_generation, refresh)`.
///
/// Routes all live banner traffic through `NotificationDispatcher` via
/// `spawn_subscription_with_holder` (zero extra `client.notifications()`
/// broadcast receivers), routes `Following` through `plan_and_connect_outbox_relays`
/// with per-relay EOSE cursors, caches `shown_keys` per `list_generation`, and
/// pauses automatically while [`subscription_coordinator::APP_IN_BACKGROUND`]
/// is true.
#[allow(clippy::too_many_arguments)]
pub fn use_new_feed_items_for_list<T: 'static, K: Eq + Hash + 'static>(
    items: ReadSignal<Vec<T>>,
    settled_sig: ReadSignal<bool>,
    list_generation: StaleGuard,
    refresh: Callback<()>,
    filter: Option<LiveSubscriptionFilter>,
    key: impl PartialEq + Clone + 'static,
    item_key: impl Fn(&T) -> K + 'static,
    event_key: impl Fn(&Event) -> K + 'static,
    accept: impl Fn(&Event) -> bool + 'static,
) -> NewFeedItems {
    let count_sig = use_signal(|| 0usize);
    #[cfg(test)]
    let stamp_sig = use_signal(|| 0u64);
    #[cfg(test)]
    let subscribed_sig = use_signal(|| false);

    let holder_base = deterministic_holder_id(filter.as_ref());
    let counter: Rc<RefCell<ArrivalCounter<K>>> =
        use_hook(|| Rc::new(RefCell::new(ArrivalCounter::new(0))));
    let shown_cache: ShownCache<K> = use_hook(|| Rc::new(RefCell::new((None, HashSet::new()))));
    let item_key_slot: ItemKeySlot<T, K> = use_hook(|| Rc::new(RefCell::new(None)));
    *item_key_slot.borrow_mut() = Some(Box::new(item_key));
    let event_key_slot: EventKeySlot<K> = use_hook(|| Rc::new(RefCell::new(None)));
    *event_key_slot.borrow_mut() = Some(Box::new(event_key));
    let accept_slot: AcceptSlot = use_hook(|| Rc::new(RefCell::new(None)));
    *accept_slot.borrow_mut() = Some(Box::new(accept));

    let stale = use_stale_guard();
    let show_guard = use_stale_guard();
    let last_reset_sig = use_signal(|| None::<(Option<LiveSubscriptionFilter>, bool, u64, String, u64, u64)>);

    let active_sub: Rc<RefCell<Option<subscription_manager::SpawnedSubscription>>> =
        use_hook(|| Rc::new(RefCell::new(None)));

    let settled = *settled_sig.read();
    let list_gen = list_generation.track();
    let account = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default();
    let _client_watch = nostr_client::NOSTR_CLIENT.read().is_some();
    let client_gen = nostr_client::client_generation();
    let show_bump = show_guard.track();
    let in_background = *subscription_coordinator::APP_IN_BACKGROUND.read();

    {
        let counter = counter.clone();
        let shown_cache = shown_cache.clone();
        let item_key_slot = item_key_slot.clone();
        let event_key_slot = event_key_slot.clone();
        let accept_slot = accept_slot.clone();
        let active_sub = active_sub.clone();
        let holder_base = holder_base.clone();
        let mut last_reset_sig = last_reset_sig;
        use_effect(use_reactive(
            (
                &filter,
                &key,
                &settled,
                &list_gen,
                &account,
                &client_gen,
                &show_bump,
                &in_background,
            ),
            move |(
                filter,
                _key,
                settled,
                list_gen,
                account,
                client_gen,
                show_bump,
                in_background,
            )| {
                let token = stale.bump();
                let mut count_sig = count_sig;

                if let Some(old_sub) = active_sub.borrow_mut().take() {
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "new_feed_items_rearm_cleanup",
                        async move {
                            old_sub.shutdown().await;
                        },
                    );
                }

                // Reset counter only when the feed inputs changed — NOT when
                // pausing/resuming solely due to `APP_IN_BACKGROUND`.
                let reset_tuple = (
                    filter.clone(),
                    settled,
                    list_gen,
                    account,
                    client_gen,
                    show_bump,
                );
                let inputs_changed = last_reset_sig.peek().as_ref() != Some(&reset_tuple);
                let stamp = if inputs_changed {
                    last_reset_sig.set(Some(reset_tuple));
                    shown_cache.borrow_mut().0 = None;
                    let now = crate::platform::timestamp::now_secs();
                    counter.borrow_mut().reset(now);
                    count_sig.set(0);
                    now
                } else {
                    let cur = counter.borrow().stamp();
                    if cur == 0 {
                        let now = crate::platform::timestamp::now_secs();
                        counter.borrow_mut().reset(now);
                        now
                    } else {
                        cur
                    }
                };

                let Some(filter) = filter.filter(|_| settled && !in_background) else {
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
                let shown_cache_ev = shown_cache.clone();
                let item_key_ev = item_key_slot.clone();
                let event_key_ev = event_key_slot.clone();
                let accept_ev = accept_slot.clone();
                let handle_event = move |event: &Event| {
                    if stale.is_stale(token) {
                        return;
                    }
                    let accepted = accept_ev.borrow().as_ref().is_some_and(|f| f(event));
                    if !accepted {
                        return;
                    }
                    let ev_key = {
                        let ek = event_key_ev.borrow();
                        let Some(f) = ek.as_ref() else {
                            return;
                        };
                        f(event)
                    };
                    let cur_gen = list_generation.current();
                    let changed = {
                        let mut cache = shown_cache_ev.borrow_mut();
                        if cache.0 != Some(cur_gen) {
                            cache.1.clear();
                            if let Some(f) = item_key_ev.borrow().as_ref() {
                                cache.1.extend(items.peek().iter().map(f));
                            }
                            cache.0 = Some(cur_gen);
                        }
                        counter_ev.borrow_mut().observe(
                            event.created_at.as_secs(),
                            ev_key,
                            true,
                            &cache.1,
                        )
                    };
                    if changed {
                        let new_count = counter_ev.borrow().count();
                        let mut count_sig = count_sig;
                        count_sig.set(new_count);
                    }
                };

                let active_sub = active_sub.clone();
                let holder_id = format!("{holder_base}:{list_gen}");
                spawn(async move {
                    let target = match filter {
                        LiveSubscriptionFilter::Global(base) => {
                            let overlap_since = Timestamp::from(stamp.saturating_sub(60));
                            let sub_filter = base.since(overlap_since);
                            subscription_manager::SubTarget::Auto(sub_filter)
                        }
                        LiveSubscriptionFilter::Following { base, authors } => {
                            if authors.is_empty() {
                                return;
                            }
                            let plan =
                                crate::stores::relay::coverage::plan_and_connect_outbox_relays(
                                    &client, &authors, false,
                                )
                                .await;
                            if stale.is_stale(token) {
                                return;
                            }
                            let per_relay_base: Vec<(nostr::types::url::RelayUrl, Filter)> =
                                if !plan.relay_authors.is_empty() {
                                    plan.relay_authors
                                        .into_iter()
                                        .map(|(url, assigned)| {
                                            (url, base.clone().authors(assigned))
                                        })
                                        .collect()
                                } else {
                                    nostr_client::connected_read_relay_urls(
                                        &client,
                                        "use_new_feed_items_following",
                                    )
                                    .await
                                    .into_iter()
                                    .map(|url| (url, base.clone().authors(authors.clone())))
                                    .collect()
                                };
                            if per_relay_base.is_empty() {
                                return;
                            }
                            let targets =
                                crate::stores::sub_assembler::build_per_relay_cursored_targets(
                                    &holder_id,
                                    per_relay_base,
                                    Some(Timestamp::from(stamp)),
                                );
                            if targets.is_empty() {
                                return;
                            }
                            subscription_manager::SubTarget::Targeted(targets)
                        }
                    };

                    match subscription_manager::spawn_subscription_with_holder(
                        client,
                        target,
                        None,
                        holder_id,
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
                            let prev = active_sub.borrow_mut().replace(guard);
                            if let Some(prev) = prev {
                                prev.shutdown().await;
                            }
                        }
                        Err(e) => {
                            log::debug!("use_new_feed_items: subscribe failed: {e}");
                        }
                    }
                });
            },
        ));
    }

    {
        let active_sub = active_sub.clone();
        use_drop(move || {
            stale.bump();
            if let Some(guard) = active_sub.borrow_mut().take() {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "new_feed_items_cleanup",
                    async move {
                        guard.shutdown().await;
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
        refresh.call(());
    });

    #[cfg(test)]
    let simulate_event = {
        let counter = counter.clone();
        let item_key_slot = item_key_slot.clone();
        let event_key_slot = event_key_slot.clone();
        let accept_slot = accept_slot.clone();
        use_callback(move |event: Event| {
            let accepted = accept_slot.borrow().as_ref().is_some_and(|f| f(&event));
            if !accepted {
                return;
            }
            let ev_key = {
                let ek = event_key_slot.borrow();
                let Some(f) = ek.as_ref() else {
                    return;
                };
                f(&event)
            };
            let shown: HashSet<K> = {
                let ik = item_key_slot.borrow();
                match ik.as_ref() {
                    Some(f) => items.peek().iter().map(f).collect(),
                    None => HashSet::new(),
                }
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
    use std::sync::Arc;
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
        *subscription_coordinator::APP_IN_BACKGROUND.write() = false;
    }

    /// N1: `ArrivalCounter` enforces `created_at > stamp`, `accept`, dedup
    /// against `shown_keys` and prior arrivals, reset, and the 99 cap.
    #[test]
    fn n1_arrival_counter_rules() {
        let mut counter = ArrivalCounter::<u32>::new(1_000);
        let shown: HashSet<u32> = HashSet::from([10]);

        assert!(!counter.observe(1_000, 1, true, &shown));
        assert!(!counter.observe(999, 2, true, &shown));
        assert_eq!(counter.count(), 0);

        assert!(!counter.observe(1_001, 3, false, &shown));
        assert_eq!(counter.count(), 0);

        assert!(!counter.observe(1_001, 10, true, &shown));
        assert_eq!(counter.count(), 0);

        assert!(counter.observe(1_001, 11, true, &shown));
        assert_eq!(counter.count(), 1);

        assert!(!counter.observe(1_002, 11, true, &shown));
        assert_eq!(counter.count(), 1);

        for k in 100..250u32 {
            counter.observe(1_005, k, true, &shown);
        }
        assert_eq!(counter.count(), MAX_ARRIVAL_COUNT);

        counter.reset(2_000);
        assert_eq!(counter.count(), 0);
        assert!(!counter.observe(2_000, 11, true, &shown));
        assert!(counter.observe(2_001, 11, true, &shown));
        assert_eq!(counter.count(), 1);
    }

    /// N2: Hook lifecycle — filter change resets count and takes a new `since`
    /// stamp, `!settled` tears down the subscription, `APP_IN_BACKGROUND`
    /// pauses without wiping the count, and `show` zeroes the count, advances
    /// the stamp, and refreshes the feed.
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

        assert!(drive_until(&mut vdom, || !loading() && subscribed() && stamp() > 0).await);
        let initial_stamp = stamp();

        let keys = Keys::generate();
        let ev1 = EventBuilder::new(Kind::Poll, "new poll")
            .custom_created_at(Timestamp::from(initial_stamp + 10))
            .finalize(&keys)
            .unwrap();
        runtime.in_scope(ScopeId::ROOT, || {
            SIMULATE.with(|s| s.borrow().unwrap().call(ev1));
        });
        assert_eq!(count(), 1);

        // Backgrounding pauses the subscription while preserving the accumulated count.
        runtime.in_scope(ScopeId::ROOT, || {
            *subscription_coordinator::APP_IN_BACKGROUND.write() = true;
        });
        assert!(drive_until(&mut vdom, || !subscribed() && count() == 1).await);
        runtime.in_scope(ScopeId::ROOT, || {
            *subscription_coordinator::APP_IN_BACKGROUND.write() = false;
        });
        assert!(drive_until(&mut vdom, || subscribed() && count() == 1).await);

        // Switch tab -> feed becomes loading (!settled) -> subscription tears down & count resets to 0.
        runtime.in_scope(ScopeId::ROOT, || {
            TAB.with(|s| s.borrow().unwrap().set(1));
        });
        assert!(drive_until(&mut vdom, || loading() && !subscribed() && count() == 0).await);

        gate.notify_one();
        assert!(drive_until(&mut vdom, || !loading() && subscribed() && stamp() >= initial_stamp).await);
        let tab1_stamp = stamp();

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

        for _ in 0..5 {
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!settled());
        assert!(!subscribed());

        runtime.in_scope(ScopeId::ROOT, || {
            *nostr_client::HAS_SIGNER.write() = true;
        });
        assert!(drive_until(&mut vdom, || settled() && subscribed()).await);
    }
}
