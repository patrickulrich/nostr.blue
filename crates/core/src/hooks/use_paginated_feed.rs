//! A feed that pages backwards through time: the shell every such page had
//! written for itself — the canonical readiness triple-gate, the stale guard,
//! account and client-rebuild reloads, uniform first-page replacement (with
//! explicit `FeedPage::keep_painted` for offline cache fallbacks), the reset
//! that re-attaches the scroll observer, the deduplicating append, and the
//! sentinel. A page says what it holds, where the next one starts, and —
//! where its feed knows — whether one follows; the route says what a page
//! is for its own feed, and what it depends on.
//!
//! The first page loads when what it depends on changes (`params`, the signed-in
//! account, `client_generation()`, or a refresh). A readiness flag flipping does
//! not load it again: it only decides whether the load may start.

use crate::hooks::use_infinite_scroll_with_generation;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

/// One page of a feed.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedPage<T> {
    pub items: Vec<T>,
    /// Where the next page starts, as the feed's own fetch reads it;
    /// `None` ends the feed.
    pub next: Option<u64>,
    /// Whether another page follows, where the feed knows it at the fetch.
    pub more: Option<bool>,
    /// When `true` on a first-page completion, keep whatever `Paint` already
    /// placed in `items` instead of replacing it with `self.items` (used for
    /// offline cache fallbacks).
    pub keep_painted: bool,
}

impl<T> FeedPage<T> {
    /// A page of a feed that serves fixed-size pages: another follows while
    /// a page comes back full, and starts after its last item.
    pub fn sized(items: Vec<T>, after: impl Fn(&T) -> u64, page_size: usize) -> Self {
        let full = items.len() >= page_size;
        Self::ending_at(items, after, Some(full))
    }

    /// A page of a feed that ends at its first empty page.
    #[cfg(test)]
    pub fn until_empty(items: Vec<T>, after: impl Fn(&T) -> u64) -> Self {
        Self::ending_at(items, after, None)
    }

    /// A page whose next one starts after its last item, with the feed's
    /// own word on whether there is one.
    pub fn ending_at(items: Vec<T>, after: impl Fn(&T) -> u64, more: Option<bool>) -> Self {
        let next = items.last().map(after);
        Self {
            items,
            next,
            more,
            keep_painted: false,
        }
    }

    /// An offline cache fallback page: preserves whatever `Paint` wrote into
    /// `items` while updating the cursor (`next`) and `more` verdict.
    pub fn keep_painted(next: Option<u64>, more: Option<bool>) -> Self {
        Self {
            items: Vec::new(),
            next,
            more,
            keep_painted: true,
        }
    }

    /// The same page, with its next one starting where the feed says — not
    /// after its last item (a page that leads with pinned items, say).
    pub fn with_next(mut self, next: Option<u64>) -> Self {
        self.next = next;
        self
    }

    /// Whether another page follows: the feed's word, or, where it has
    /// none, whether this page held anything.
    fn more_follows(&self) -> bool {
        self.more.unwrap_or(!self.items.is_empty())
    }
}

/// A way for a page's fetch to show items before it returns — a cached page
/// while the relays answer. What is painted joins the list at once
/// (replacing it for the first page, deduplicating and appending for the next).
/// On a first page, the returned `FeedPage` replaces `items` unless
/// `FeedPage::keep_painted` is returned.
#[derive(Clone)]
pub struct Paint<T: 'static> {
    sink: Rc<dyn Fn(Vec<T>)>,
    stale: Rc<dyn Fn() -> bool>,
}

impl<T: 'static> Paint<T> {
    /// Show `items` now. Nothing happens once the request they belong to
    /// has been superseded.
    pub fn call(&self, items: Vec<T>) {
        if self.is_stale() {
            return;
        }
        (self.sink)(items);
    }

    /// Whether the request this `Paint` belongs to has been superseded.
    pub fn is_stale(&self) -> bool {
        (self.stale)()
    }

    /// Run a side-effect closure (e.g. updating a route's `effective_feed` or
    /// `followed` signal) only if this request has not been superseded.
    pub fn if_current(&self, f: impl FnOnce()) {
        if !self.is_stale() {
            f();
        }
    }
}

/// `shown`, then `incoming` without what `shown` holds and without its own
/// repeats.
fn without_repeats<T: Clone, Q: std::hash::Hash + Eq>(
    shown: &[T],
    incoming: Vec<T>,
    key: &impl Fn(&T) -> Q,
) -> Vec<T> {
    let mut seen: HashSet<Q> = shown.iter().map(key).collect();
    incoming
        .into_iter()
        .filter(|item| seen.insert(key(item)))
        .collect()
}

/// How a paginated feed triggers subsequent pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingMode {
    /// Automatically load the next page when the sentinel element enters view.
    Sentinel,
    /// Load subsequent pages only when the page calls `feed.load_more`; keeps
    /// scroll observers and polling inactive.
    #[cfg(test)]
    Manual,
}

/// A feed paging backwards: its items, its state, and what asks for more.
pub struct PaginatedFeed<T: 'static> {
    pub items: Signal<Vec<T>>,
    /// The first page is on its way.
    pub loading: Signal<bool>,
    /// The next page is on its way.
    pub loading_more: Signal<bool>,
    /// Whether the canonical readiness triple-gate and page-specific `ready`
    /// predicate are all satisfied.
    pub ready: Memo<bool>,
    /// Whether the first page for the current selection/account has completed
    /// successfully (`false` while waiting for readiness, loading, errored, or
    /// right after an account change).
    pub settled: ReadSignal<bool>,
    pub error: Signal<Option<String>>,
    /// Error from the most recent later-page load; pauses sentinel auto-loads
    /// until cleared by `retry_load_more` or a reload.
    pub load_more_error: Signal<Option<String>>,
    pub has_more: Signal<bool>,
    /// Load the first page again.
    pub refresh: Callback<()>,
    /// Load the next page (used by manual paging buttons or sentinel triggers).
    pub load_more: Callback<()>,
    /// Clear `load_more_error` and retry loading the failed page at the same cursor.
    pub retry_load_more: Callback<()>,
    /// The id of the sentinel element at the end of the list.
    pub sentinel_id: String,
    /// The list's generation: bump it after replacing the list from outside
    /// the hook (a filter of its own), so the scroll observer finds the new
    /// sentinel.
    pub list_generation: StaleGuard,
    #[cfg(test)]
    next_cursor: Signal<Option<u64>>,
    #[cfg(test)]
    scroll_active: Signal<bool>,
}

/// The feed whose pages `fetch` reads: the first page when `params` — a
/// prop, or a value read off a signal, taken by value on every render — the
/// signed-in account, `nostr_client::client_generation()`, or a refresh
/// changes, and the next when the reader reaches the end of the list.
///
/// Delegates to [`use_paginated_feed_with_mode`] with [`PagingMode::Sentinel`].
pub fn use_paginated_feed<T, Q, P, RF, F, Fut, K>(
    params: P,
    ready: RF,
    fetch: F,
    key: K,
) -> PaginatedFeed<T>
where
    T: Clone + PartialEq + 'static,
    Q: std::hash::Hash + Eq + 'static,
    P: PartialEq + Clone + 'static,
    RF: Fn() -> bool + Copy + 'static,
    F: Fn(P, Option<u64>, Paint<T>) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<FeedPage<T>, String>> + 'static,
    K: Fn(&T) -> Q + Copy + 'static,
{
    use_paginated_feed_with_mode(params, ready, fetch, key, PagingMode::Sentinel)
}

/// The feed whose pages `fetch` reads, with an explicit [`PagingMode`].
///
/// The hook enforces the canonical readiness triple-gate (`CLIENT_INITIALIZED`,
/// signer restoration when the login method requires a signer, and
/// `USER_RELAYS_APPLIED` when a signer is attached); `ready` carries only extra
/// page-specific predicates. `fetch` must not mutate `params` on fallback — use
/// a separate page-owned display signal. Every first-page `Ok(page)` replaces
/// `items` uniformly unless `page.keep_painted` is `true`. Under
/// [`PagingMode::Manual`], scroll observers and polling stay inactive and pages
/// call `feed.load_more`. Failed later pages land in `load_more_error` (pausing
/// sentinel auto-loads) and retry at the same cursor via `retry_load_more`.
type BoxedPageFuture<T> = Pin<Box<dyn Future<Output = Result<FeedPage<T>, String>>>>;
type BoxedCacheFuture<T> = Pin<Box<dyn Future<Output = Vec<T>>>>;
type BoxedFetchFn<T, P> = Rc<dyn Fn(P, Option<u64>, Paint<T>) -> BoxedPageFuture<T>>;
type BoxedCacheFn<T, P> = Rc<dyn Fn(P) -> BoxedCacheFuture<T>>;
type BoxedDedupFn<T> = Rc<dyn Fn(&[T], Vec<T>) -> Vec<T>>;

#[inline(never)]
fn use_canonical_readiness_memos(ready: Rc<dyn Fn() -> bool>) -> (Memo<bool>, Memo<bool>) {
    let ready_local = Rc::clone(&ready);
    let local_ready_memo =
        use_memo(move || ready_local() && *nostr_client::CLIENT_INITIALIZED.read());
    let ready_memo = use_memo(move || {
        let extra_ready = ready();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *relay::USER_RELAYS_APPLIED.read();
        let (is_authenticated, login_method) = {
            let auth = auth_store::AUTH_STATE.read();
            (auth.is_authenticated, auth.login_method.clone())
        };
        extra_ready
            && client_initialized
            && !(is_authenticated
                && login_method
                    .as_ref()
                    .is_some_and(auth_store::LoginMethod::requires_signer)
                && !has_signer)
            && !(has_signer && !relays_applied)
    });
    (local_ready_memo, ready_memo)
}

pub fn use_paginated_feed_with_mode<T, Q, P, RF, F, Fut, K>(
    params: P,
    ready: RF,
    fetch: F,
    key: K,
    mode: PagingMode,
) -> PaginatedFeed<T>
where
    T: Clone + PartialEq + 'static,
    Q: std::hash::Hash + Eq + 'static,
    P: PartialEq + Clone + 'static,
    RF: Fn() -> bool + Copy + 'static,
    F: Fn(P, Option<u64>, Paint<T>) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<FeedPage<T>, String>> + 'static,
    K: Fn(&T) -> Q + Copy + 'static,
{
    let fetch_boxed: BoxedFetchFn<T, P> = Rc::new(move |p, cursor, paint| {
        Box::pin(fetch(p, cursor, paint))
    });
    let dedup_boxed: BoxedDedupFn<T> =
        Rc::new(move |shown, incoming| without_repeats(shown, incoming, &key));
    use_paginated_feed_inner(
        params,
        Rc::new(ready),
        None,
        fetch_boxed,
        dedup_boxed,
        mode,
    )
}

/// Like [`use_paginated_feed_with_mode`], additionally accepting a fast
/// offline-first `read_local_cache` phase that paints locally cached items as
/// soon as `CLIENT_INITIALIZED` is true — even while `USER_RELAYS_APPLIED` is
/// still settling on cold boot — without setting `settled = true` or flashing
/// an empty state before the network phase runs.
#[allow(dead_code)]
pub fn use_paginated_feed_with_local_cache<T, Q, P, RF, C, CFut, F, Fut, K>(
    params: P,
    ready: RF,
    read_local_cache: C,
    fetch: F,
    key: K,
    mode: PagingMode,
) -> PaginatedFeed<T>
where
    T: Clone + PartialEq + 'static,
    Q: std::hash::Hash + Eq + 'static,
    P: PartialEq + Clone + 'static,
    RF: Fn() -> bool + Copy + 'static,
    C: Fn(P) -> CFut + Clone + 'static,
    CFut: Future<Output = Vec<T>> + 'static,
    F: Fn(P, Option<u64>, Paint<T>) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<FeedPage<T>, String>> + 'static,
    K: Fn(&T) -> Q + Copy + 'static,
{
    let cache_boxed: BoxedCacheFn<T, P> =
        Rc::new(move |p| Box::pin(read_local_cache(p)));
    let fetch_boxed: BoxedFetchFn<T, P> = Rc::new(move |p, cursor, paint| {
        Box::pin(fetch(p, cursor, paint))
    });
    let dedup_boxed: BoxedDedupFn<T> =
        Rc::new(move |shown, incoming| without_repeats(shown, incoming, &key));
    use_paginated_feed_inner(
        params,
        Rc::new(ready),
        Some(cache_boxed),
        fetch_boxed,
        dedup_boxed,
        mode,
    )
}

#[inline(never)]
fn use_paginated_feed_inner<T, P>(
    params: P,
    ready: Rc<dyn Fn() -> bool>,
    read_local_cache: Option<BoxedCacheFn<T, P>>,
    fetch: BoxedFetchFn<T, P>,
    dedup: BoxedDedupFn<T>,
    mode: PagingMode,
) -> PaginatedFeed<T>
where
    T: Clone + PartialEq + 'static,
    P: PartialEq + Clone + 'static,
{
    let items = use_signal(Vec::<T>::new);
    let loading = use_signal(|| false);
    let loading_more = use_signal(|| false);
    let settled = use_signal(|| false);
    let error = use_signal(|| None::<String>);
    let load_more_error = use_signal(|| None::<String>);
    let has_more = use_signal(|| true);
    let next = use_signal(|| None::<u64>);
    let request = use_stale_guard();
    let refresh_request = use_stale_guard();
    let list_generation = use_stale_guard();
    // What the first page on screen was loaded for: its parameters, the
    // refresh stamp, the signed-in account, and the client generation.
    let loaded_for = use_signal(|| Option::<(P, u64, String, u64)>::None);
    let cache_painted_for = use_signal(|| Option::<(P, String, u64)>::None);

    // Tracked reads for the local-cache gate (`CLIENT_INITIALIZED && ready()`)
    // and the canonical network readiness triple-gate (`USER_RELAYS_APPLIED`).
    let (local_ready_memo, ready_memo) = use_canonical_readiness_memos(ready);
    let local_ready = *local_ready_memo.read();
    let canonical_ready = *ready_memo.read();
    let account = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default();
    let _client_watch = nostr_client::NOSTR_CLIENT.read().is_some();
    let client_gen = nostr_client::client_generation();
    let fetch_first = fetch.clone();
    let dedup_first = dedup.clone();
    let refreshed = refresh_request.track();
    use_effect(use_reactive(
        (&params, &local_ready, &canonical_ready, &refreshed, &account, &client_gen),
        move |(params, local_ready, canonical_ready, refreshed, account, client_gen)| {
            // Written through copies: this closure runs again.
            let (mut items_sig, mut loaded_for, mut loading, mut loading_more, mut settled_sig) =
                (items, loaded_for, loading, loading_more, settled);
            let (mut error, mut load_more_error, mut has_more, mut next) =
                (error, load_more_error, has_more, next);
            let mut cache_painted_for = cache_painted_for;

            let prev = loaded_for.peek().clone();
            let account_changed = prev
                .as_ref()
                .is_some_and(|(_, _, prev_account, _)| prev_account != &account);
            if account_changed {
                // Clear the previous account's items immediately, even before
                // the new account's relays finish settling.
                items_sig.set(Vec::new());
                loading.set(false);
                loading_more.set(false);
                settled_sig.set(false);
                error.set(None);
                load_more_error.set(None);
                has_more.set(true);
                next.set(None);
                loaded_for.set(None);
                cache_painted_for.set(None);
                request.bump();
                list_generation.bump();
            }

            if !canonical_ready {
                if local_ready
                    && let Some(ref read_cache) = read_local_cache
                    && cache_painted_for.peek().as_ref()
                        != Some(&(params.clone(), account.clone(), client_gen))
                {
                    cache_painted_for.set(Some((params.clone(), account.clone(), client_gen)));
                    loading.set(true);
                    let current = request.bump();
                    let read_cache = read_cache.clone();
                    let mut items = items_sig;
                    spawn(async move {
                        let cached_items = read_cache(params).await;
                        if !request.is_stale(current) && !cached_items.is_empty() {
                            items.set(cached_items);
                        }
                    });
                }
                return;
            }
            if prev.as_ref() == Some(&(params.clone(), refreshed, account.clone(), client_gen)) {
                // Only a readiness flag moved: the page is the one already shown.
                return;
            }
            let selection_changed = prev.as_ref().is_some_and(
                |(prev_params, _, prev_account, _)| {
                    prev_params != &params || prev_account != &account
                },
            );
            if selection_changed && !account_changed {
                items_sig.set(Vec::new());
            }

            loaded_for.set(Some((params.clone(), refreshed, account, client_gen)));
            loading.set(true);
            settled_sig.set(false);
            error.set(None);
            load_more_error.set(None);
            has_more.set(true);
            next.set(None);
            loading_more.set(false);
            // The list is replaced — its sentinel with it — while `has_more`
            // stays true: the scroll observer must find the new one.
            list_generation.bump();
            let current = request.bump();
            // Copies for the task: it outlives this run of the effect.
            let (mut items, mut has_more, mut next, mut loading, mut error, mut settled) =
                (items, has_more, next, loading, error, settled);
            let fetch_first = fetch_first.clone();
            let dedup_first = dedup_first.clone();
            let paint = Paint {
                sink: Rc::new(move |shown: Vec<T>| {
                    let mut items = items;
                    items.set(shown);
                }),
                stale: Rc::new(move || request.is_stale(current)),
            };
            spawn(async move {
                let page = fetch_first(params, None, paint).await;
                if request.is_stale(current) {
                    return;
                }
                match page {
                    Ok(page) => {
                        let (more_follows, page_next, keep_painted) =
                            (page.more_follows(), page.next, page.keep_painted);
                        has_more.set(more_follows);
                        next.set(page_next);
                        if !keep_painted {
                            let fresh = dedup_first(&[], page.items);
                            items.set(fresh);
                        }
                        settled.set(true);
                    }
                    Err(e) => error.set(Some(e)),
                }
                loading.set(false);
            });
        },
    ));

    let load_more = use_callback(move |()| {
        if *loading.peek()
            || *loading_more.peek()
            || !*has_more.peek()
            || load_more_error.peek().is_some()
        {
            return;
        }
        let Some(cursor) = *next.peek() else {
            return;
        };
        // The feed the first page was loaded for — it is still this one, or
        // its reload is about to retire what this would add.
        let Some((params, _, _, _)) = loaded_for.peek().clone() else {
            return;
        };
        // Copies for the task: a callback is called again.
        let (mut items, mut has_more, mut next, mut loading_more, mut load_more_error) =
            (items, has_more, next, loading_more, load_more_error);
        loading_more.set(true);
        let current = request.bump();
        let fetch = fetch.clone();
        let dedup_paint = dedup.clone();
        let dedup_final = dedup.clone();
        let paint = Paint {
            sink: Rc::new(move |shown: Vec<T>| {
                let mut items = items;
                let fresh = dedup_paint(&items.peek(), shown);
                items.write().extend(fresh);
            }),
            stale: Rc::new(move || request.is_stale(current)),
        };
        spawn(async move {
            let page = fetch(params, Some(cursor), paint).await;
            if request.is_stale(current) {
                return;
            }
            match page {
                Ok(page) => {
                    let (more_follows, page_next) = (page.more_follows(), page.next);
                    let fresh = dedup_final(&items.peek(), page.items);
                    // A page that added nothing and did not move the cursor
                    // is going in circles: the feed ends here.
                    let going_in_circles = fresh.is_empty() && page_next == Some(cursor);
                    has_more.set(more_follows && !going_in_circles);
                    next.set(page_next);
                    items.write().extend(fresh);
                }
                Err(e) => {
                    log::error!("Failed to load the next page: {}", e);
                    load_more_error.set(Some(e));
                }
            }
            loading_more.set(false);
        });
    });

    let retry_load_more = use_callback(move |()| {
        let mut load_more_error = load_more_error;
        load_more_error.set(None);
        load_more.call(());
    });

    let refresh = use_callback(move |()| {
        refresh_request.bump();
    });

    let mut scroll_active = use_signal(move || mode == PagingMode::Sentinel);
    use_effect(move || {
        let active = mode == PagingMode::Sentinel
            && *has_more.read()
            && load_more_error.read().is_none();
        if *scroll_active.peek() != active {
            scroll_active.set(active);
        }
    });

    let sentinel_id = use_infinite_scroll_with_generation(
        move || load_more.call(()),
        scroll_active,
        loading_more,
        list_generation,
    );

    PaginatedFeed {
        items,
        loading,
        loading_more,
        ready: ready_memo,
        settled: ReadSignal::from(settled),
        error,
        load_more_error,
        has_more,
        refresh,
        load_more,
        retry_load_more,
        sentinel_id,
        list_generation,
        #[cfg(test)]
        next_cursor: next,
        #[cfg(test)]
        scroll_active,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed-size page is followed by another while it comes back full,
    /// and the next starts after its last item.
    #[test]
    fn a_sized_page_knows_whether_another_follows() {
        let full = FeedPage::sized(vec![1, 2, 3], |item| item * 10, 3);
        assert_eq!((full.next, full.more), (Some(30), Some(true)));
        let short = FeedPage::sized(vec![1], |item| item * 10, 3);
        assert_eq!((short.next, short.more), (Some(10), Some(false)));
        let empty = FeedPage::sized(Vec::<u64>::new(), |item| item * 10, 3);
        assert_eq!((empty.next, empty.more), (None, Some(false)));
    }

    /// A page of a feed that ends at an empty page says so by being empty.
    #[test]
    fn a_page_ends_at_the_first_empty_one() {
        let page = FeedPage::until_empty(vec![7, 8], |item| item - 1);
        assert_eq!((page.next, page.more_follows()), (Some(7), true));
        let empty = FeedPage::until_empty(Vec::<u64>::new(), |item| item - 1);
        assert_eq!((empty.next, empty.more_follows()), (None, false));
    }

    /// A returned page joins what was shown without repeating it, and
    /// drops its own repeats.
    #[test]
    fn a_returned_page_never_repeats_what_is_shown() {
        let key = |item: &u32| *item;
        assert_eq!(without_repeats(&[1, 2], vec![2, 3, 3, 4], &key), [3, 4]);
        assert_eq!(without_repeats(&[9], vec![1], &key), [1]);
        assert!(without_repeats(&[1, 2], vec![1, 2], &key).is_empty());
    }
}

#[cfg(test)]
mod hook_tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    static HOOK_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

    /// H1.1: Selection change clears `items` while loading and replaces with the
    /// new selection's items once they arrive.
    #[tokio::test]
    async fn h1_1_selection_change_clears_and_replaces() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static PARAMS: RefCell<Option<Signal<&'static str>>> = const { RefCell::new(None) };
            static ITEMS: RefCell<Option<Signal<Vec<&'static str>>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static GATE: RefCell<Option<Arc<tokio::sync::Notify>>> = const { RefCell::new(None) };
        }
        let b_gate = Arc::new(tokio::sync::Notify::new());
        GATE.with(|g| *g.borrow_mut() = Some(b_gate.clone()));

        #[component]
        fn SelectionApp() -> Element {
            let params = use_signal(|| "a");
            PARAMS.with(|s| *s.borrow_mut() = Some(params));
            let feed = use_paginated_feed(
                *params.read(),
                || true,
                move |p: &'static str, _until: Option<u64>, _paint: Paint<&'static str>| {
                    let gate = GATE.with(|g| g.borrow().clone().unwrap());
                    async move {
                        if p == "a" {
                            Ok(FeedPage::ending_at(vec!["a1", "a2"], |_| 10, Some(true)))
                        } else {
                            gate.notified().await;
                            Ok(FeedPage::ending_at(vec!["b1"], |_| 20, Some(false)))
                        }
                    }
                },
                |item: &&'static str| *item,
            );
            ITEMS.with(|s| *s.borrow_mut() = Some(feed.items));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(SelectionApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let items = || ITEMS.with(|s| s.borrow().unwrap().peek().clone());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());

        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["a1", "a2"]).await);

        // Switch selection to "b": `items` must clear immediately while "b" is in flight.
        runtime.in_scope(ScopeId::ROOT, || {
            PARAMS.with(|s| s.borrow().unwrap().set("b"));
        });
        assert!(drive_until(&mut vdom, || loading() && items().is_empty()).await);

        // Release "b"'s fetch and confirm only "b1" is present.
        b_gate.notify_one();
        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["b1"]).await);
    }

    /// H1.2: Refresh replaces the list (dropping previously appended older pages).
    #[tokio::test]
    async fn h1_2_refresh_replaces_entire_list() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static ITEMS: RefCell<Option<Signal<Vec<&'static str>>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static REFRESH: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static CALLS: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
        }
        let calls = Arc::new(AtomicUsize::new(0));
        CALLS.with(|c| *c.borrow_mut() = Some(calls.clone()));

        #[component]
        fn RefreshApp() -> Element {
            let feed = use_paginated_feed(
                "feed",
                || true,
                move |_p, _until, _paint: Paint<&'static str>| {
                    let calls = CALLS.with(|c| c.borrow().clone().unwrap());
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            Ok(FeedPage::ending_at(vec!["a1", "a2"], |_| 10, Some(true)))
                        } else {
                            Ok(FeedPage::ending_at(vec!["a0", "a1", "a2"], |_| 10, Some(true)))
                        }
                    }
                },
                |item: &&'static str| *item,
            );
            ITEMS.with(|s| *s.borrow_mut() = Some(feed.items));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            REFRESH.with(|s| *s.borrow_mut() = Some(feed.refresh));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(RefreshApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let items = || ITEMS.with(|s| s.borrow().unwrap().peek().clone());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());

        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["a1", "a2"]).await);

        // Simulate page 2 already appended.
        runtime.in_scope(ScopeId::ROOT, || {
            ITEMS.with(|s| s.borrow().unwrap().write().push("a3"));
        });
        assert_eq!(items(), vec!["a1", "a2", "a3"]);

        // Trigger refresh and confirm list is replaced with [a0, a1, a2].
        runtime.in_scope(ScopeId::ROOT, || {
            REFRESH.with(|s| s.borrow().unwrap().call(()));
        });
        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["a0", "a1", "a2"]).await);
    }

    /// H1.3: Uniform first-page replacement over painted cache (a) and
    /// `FeedPage::keep_painted` preserving painted cache and cursor on both
    /// first load and reload (b).
    #[tokio::test]
    async fn h1_3_first_page_replacement_and_keep_painted() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static MODE: RefCell<Option<Signal<u8>>> = const { RefCell::new(None) };
            static ITEMS: RefCell<Option<Signal<Vec<&'static str>>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static NEXT: RefCell<Option<Signal<Option<u64>>>> = const { RefCell::new(None) };
            static REFRESH: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static CALLS: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
        }
        let calls = Arc::new(AtomicUsize::new(0));
        CALLS.with(|c| *c.borrow_mut() = Some(calls.clone()));

        #[component]
        fn PaintApp() -> Element {
            let mode = use_signal(|| 0u8);
            MODE.with(|s| *s.borrow_mut() = Some(mode));
            let feed = use_paginated_feed(
                *mode.read(),
                || true,
                move |m: u8, _until, paint: Paint<&'static str>| {
                    let calls = CALLS.with(|c| c.borrow().clone().unwrap());
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        paint.call(vec!["c1", "c2"]);
                        if m == 0 {
                            Ok(FeedPage::ending_at(vec!["n1", "c1", "c2"], |_| 50, Some(true)))
                        } else {
                            Ok(FeedPage::keep_painted(Some(100), Some(true)))
                        }
                    }
                },
                |item: &&'static str| *item,
            );
            ITEMS.with(|s| *s.borrow_mut() = Some(feed.items));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            NEXT.with(|s| *s.borrow_mut() = Some(feed.next_cursor));
            REFRESH.with(|s| *s.borrow_mut() = Some(feed.refresh));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(PaintApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let items = || ITEMS.with(|s| s.borrow().unwrap().peek().clone());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());
        let next = || NEXT.with(|s| *s.borrow().unwrap().peek());

        // (a) Painted [c1, c2], returned [n1, c1, c2] -> replaced newest-first.
        assert!(drive_until(&mut vdom, || !loading() && calls.load(Ordering::SeqCst) == 1).await);
        assert_eq!(items(), vec!["n1", "c1", "c2"]);
        assert_eq!(next(), Some(50));

        // (b) Switch to offline keep_painted: first load keeps [c1, c2] and cursor Some(100).
        runtime.in_scope(ScopeId::ROOT, || {
            MODE.with(|s| s.borrow().unwrap().set(1));
        });
        assert!(drive_until(&mut vdom, || !loading() && calls.load(Ordering::SeqCst) == 2).await);
        assert_eq!(items(), vec!["c1", "c2"]);
        assert_eq!(next(), Some(100));

        // Reload (refresh) also keeps [c1, c2] and cursor Some(100).
        runtime.in_scope(ScopeId::ROOT, || {
            REFRESH.with(|s| s.borrow().unwrap().call(()));
        });
        assert!(drive_until(&mut vdom, || !loading() && calls.load(Ordering::SeqCst) == 3).await);
        assert_eq!(items(), vec!["c1", "c2"]);
        assert_eq!(next(), Some(100));
    }

    /// H1.4: Account change clears immediately (even before `USER_RELAYS_APPLIED`)
    /// and reloads once ready.
    #[tokio::test]
    async fn h1_4_account_change_clears_before_relays_and_reloads_when_ready() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static ITEMS: RefCell<Option<Signal<Vec<String>>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
        }

        #[component]
        fn AccountApp() -> Element {
            let feed = use_paginated_feed(
                "feed",
                || true,
                move |_p, _until, _paint: Paint<String>| async move {
                    let acc = auth_store::AUTH_STATE
                        .peek()
                        .pubkey
                        .clone()
                        .unwrap_or_else(|| "anon".to_string());
                    Ok(FeedPage::ending_at(vec![format!("item-{acc}")], |_| 1, Some(false)))
                },
                |item: &String| item.clone(),
            );
            ITEMS.with(|s| *s.borrow_mut() = Some(feed.items));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(AccountApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, || {
            reset_globals();
            *nostr_client::HAS_SIGNER.write() = true;
            *relay::USER_RELAYS_APPLIED.write() = true;
            *auth_store::AUTH_STATE.write() = auth_store::AuthState {
                pubkey: Some("alice".to_string()),
                is_authenticated: true,
                login_method: Some(auth_store::LoginMethod::PrivateKey),
            };
        });
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let items = || ITEMS.with(|s| s.borrow().unwrap().peek().clone());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());

        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["item-alice"]).await);

        // Switch to bob while bob's relays are not applied yet.
        runtime.in_scope(ScopeId::ROOT, || {
            *relay::USER_RELAYS_APPLIED.write() = false;
            *auth_store::AUTH_STATE.write() = auth_store::AuthState {
                pubkey: Some("bob".to_string()),
                is_authenticated: true,
                login_method: Some(auth_store::LoginMethod::PrivateKey),
            };
        });
        assert!(drive_until(&mut vdom, || items().is_empty()).await);
        // Must stay empty (not loaded yet) while relays_applied is false.
        assert!(!loading());
        assert!(items().is_empty());

        // Now bob's relays apply -> bob's feed loads.
        runtime.in_scope(ScopeId::ROOT, || {
            *relay::USER_RELAYS_APPLIED.write() = true;
        });
        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["item-bob"]).await);
        runtime.in_scope(ScopeId::ROOT, reset_globals);
    }

    /// H1.5: Readiness flip alone does not reload once the page is loaded.
    #[tokio::test]
    async fn h1_5_readiness_flip_does_not_reload() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static EXTRA_READY: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static CALLS: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
        }
        let calls = Arc::new(AtomicUsize::new(0));
        CALLS.with(|c| *c.borrow_mut() = Some(calls.clone()));

        #[component]
        fn ReadyApp() -> Element {
            let extra_ready = use_signal(|| true);
            EXTRA_READY.with(|s| *s.borrow_mut() = Some(extra_ready));
            let feed = use_paginated_feed(
                "feed",
                move || *extra_ready.read(),
                move |_p, _until, _paint: Paint<&'static str>| {
                    let calls = CALLS.with(|c| c.borrow().clone().unwrap());
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(FeedPage::ending_at(vec!["a1"], |_| 1, Some(false)))
                    }
                },
                |item: &&'static str| *item,
            );
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(ReadyApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());
        assert!(drive_until(&mut vdom, || !loading() && calls.load(Ordering::SeqCst) == 1).await);

        // Flip ready false -> true and pump the runtime.
        runtime.in_scope(ScopeId::ROOT, || {
            EXTRA_READY.with(|s| s.borrow().unwrap().set(false));
        });
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
        runtime.in_scope(ScopeId::ROOT, || {
            EXTRA_READY.with(|s| s.borrow().unwrap().set(true));
        });
        for _ in 0..10 {
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// H1.6: Same-account `client_generation` increment triggers a replacement
    /// reload without clearing `items` first.
    #[tokio::test]
    async fn h1_6_client_generation_increment_reloads_without_clearing() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static ITEMS: RefCell<Option<Signal<Vec<&'static str>>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static CALLS: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
            static GATE: RefCell<Option<Arc<tokio::sync::Notify>>> = const { RefCell::new(None) };
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        CALLS.with(|c| *c.borrow_mut() = Some(calls.clone()));
        GATE.with(|g| *g.borrow_mut() = Some(gate.clone()));

        #[component]
        fn ClientGenApp() -> Element {
            let feed = use_paginated_feed(
                "feed",
                || true,
                move |_p, _until, _paint: Paint<&'static str>| {
                    let calls = CALLS.with(|c| c.borrow().clone().unwrap());
                    let gate = GATE.with(|g| g.borrow().clone().unwrap());
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            Ok(FeedPage::ending_at(vec!["gen1"], |_| 10, Some(true)))
                        } else {
                            gate.notified().await;
                            Ok(FeedPage::ending_at(vec!["gen2"], |_| 20, Some(true)))
                        }
                    }
                },
                |item: &&'static str| *item,
            );
            ITEMS.with(|s| *s.borrow_mut() = Some(feed.items));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(ClientGenApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let items = || ITEMS.with(|s| s.borrow().unwrap().peek().clone());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());

        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["gen1"]).await);

        // Simulate `rebuild_client`: increment `CLIENT_GENERATION` before touching `NOSTR_CLIENT`.
        runtime.in_scope(ScopeId::ROOT, || {
            nostr_client::CLIENT_GENERATION.fetch_add(1, Ordering::SeqCst);
            let current = nostr_client::NOSTR_CLIENT.peek().clone();
            *nostr_client::NOSTR_CLIENT.write() = current;
        });

        // Reload starts while previous items remain on screen.
        assert!(drive_until(&mut vdom, || loading() && calls.load(Ordering::SeqCst) == 2).await);
        assert_eq!(items(), vec!["gen1"]);

        // Release reload and verify replacement.
        gate.notify_one();
        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["gen2"]).await);
    }

    /// H2.1: A failed later page sets `load_more_error`, leaves `items`
    /// unchanged, and `retry_load_more` clears the error and requests the
    /// same cursor.
    #[tokio::test]
    async fn h2_1_failed_later_page_sets_error_and_retries_same_cursor() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        type CursorLog = Arc<std::sync::Mutex<Vec<Option<u64>>>>;
        thread_local! {
            static ITEMS: RefCell<Option<Signal<Vec<&'static str>>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static LOADING_MORE: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static LOAD_MORE_ERROR: RefCell<Option<Signal<Option<String>>>> = const { RefCell::new(None) };
            static LOAD_MORE: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static RETRY: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static CURSORS: RefCell<Option<CursorLog>> = const { RefCell::new(None) };
        }
        let cursors = Arc::new(std::sync::Mutex::new(Vec::<Option<u64>>::new()));
        CURSORS.with(|c| *c.borrow_mut() = Some(cursors.clone()));

        #[component]
        fn RetryApp() -> Element {
            let feed = use_paginated_feed(
                "feed",
                || true,
                move |_p, until: Option<u64>, _paint: Paint<&'static str>| {
                    let cursors = CURSORS.with(|c| c.borrow().clone().unwrap());
                    async move {
                        let n = {
                            let mut log = cursors.lock().unwrap();
                            log.push(until);
                            log.len()
                        };
                        match n {
                            1 => Ok(FeedPage::ending_at(vec!["a1", "a2"], |_| 100, Some(true))),
                            2 => Err("temporary relay timeout".to_string()),
                            _ => Ok(FeedPage::ending_at(vec!["a3"], |_| 50, Some(false))),
                        }
                    }
                },
                |item: &&'static str| *item,
            );
            ITEMS.with(|s| *s.borrow_mut() = Some(feed.items));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            LOADING_MORE.with(|s| *s.borrow_mut() = Some(feed.loading_more));
            LOAD_MORE_ERROR.with(|s| *s.borrow_mut() = Some(feed.load_more_error));
            LOAD_MORE.with(|s| *s.borrow_mut() = Some(feed.load_more));
            RETRY.with(|s| *s.borrow_mut() = Some(feed.retry_load_more));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(RetryApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let items = || ITEMS.with(|s| s.borrow().unwrap().peek().clone());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());
        let loading_more = || LOADING_MORE.with(|s| *s.borrow().unwrap().peek());
        let load_more_error = || LOAD_MORE_ERROR.with(|s| s.borrow().unwrap().peek().clone());

        assert!(drive_until(&mut vdom, || !loading() && items() == vec!["a1", "a2"]).await);

        // Request page 2 -> fails.
        runtime.in_scope(ScopeId::ROOT, || {
            LOAD_MORE.with(|s| s.borrow().unwrap().call(()));
        });
        assert!(drive_until(&mut vdom, || !loading_more() && load_more_error().is_some()).await);
        assert_eq!(load_more_error().as_deref(), Some("temporary relay timeout"));
        assert_eq!(items(), vec!["a1", "a2"]);

        // Retry -> clears error, requests same cursor `Some(100)`, appends `a3`.
        runtime.in_scope(ScopeId::ROOT, || {
            RETRY.with(|s| s.borrow().unwrap().call(()));
        });
        assert!(drive_until(&mut vdom, || !loading_more() && items() == vec!["a1", "a2", "a3"]).await);
        assert!(load_more_error().is_none());
        assert_eq!(
            *cursors.lock().unwrap(),
            vec![None, Some(100), Some(100)]
        );
    }

    /// H2.2: `PagingMode::Manual` keeps `scroll_active == false`; under
    /// `PagingMode::Sentinel`, setting `load_more_error` flips `scroll_active`
    /// to `false` and `load_more` returns early until `retry_load_more` runs.
    #[tokio::test]
    async fn h2_2_manual_mode_and_error_paused_sentinel() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        // Part A: PagingMode::Manual keeps scroll_active == false.
        thread_local! {
            static MANUAL_SCROLL: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static MANUAL_LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
        }

        #[component]
        fn ManualApp() -> Element {
            let feed = use_paginated_feed_with_mode(
                "feed",
                || true,
                move |_p, _until, _paint: Paint<&'static str>| async move {
                    Ok(FeedPage::ending_at(vec!["m1"], |_| 10, Some(true)))
                },
                |item: &&'static str| *item,
                PagingMode::Manual,
            );
            MANUAL_SCROLL.with(|s| *s.borrow_mut() = Some(feed.scroll_active));
            MANUAL_LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            rsx! { div {} }
        }

        let mut manual_vdom = VirtualDom::new(ManualApp);
        let manual_rt = manual_vdom.runtime();
        let _manual_rt_guard = dioxus_core::RuntimeGuard::new(manual_rt.clone());
        manual_rt.in_scope(ScopeId::ROOT, reset_globals);
        manual_vdom.rebuild_in_place();
        manual_vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
        let manual_loading = || MANUAL_LOADING.with(|s| *s.borrow().unwrap().peek());
        assert!(drive_until(&mut manual_vdom, || !manual_loading()).await);
        assert!(!MANUAL_SCROLL.with(|s| *s.borrow().unwrap().peek()));
        drop(_manual_rt_guard);
        drop(manual_vdom);

        // Part B: PagingMode::Sentinel pauses scroll_active and guards load_more on error.
        thread_local! {
            static SENTINEL_SCROLL: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static SENTINEL_LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static SENTINEL_LOADING_MORE: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static SENTINEL_ERR: RefCell<Option<Signal<Option<String>>>> = const { RefCell::new(None) };
            static SENTINEL_LOAD_MORE: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static SENTINEL_RETRY: RefCell<Option<Callback<()>>> = const { RefCell::new(None) };
            static SENTINEL_CALLS: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
        }
        let calls = Arc::new(AtomicUsize::new(0));
        SENTINEL_CALLS.with(|c| *c.borrow_mut() = Some(calls.clone()));

        #[component]
        fn SentinelApp() -> Element {
            let feed = use_paginated_feed_with_mode(
                "feed",
                || true,
                move |_p, _until, _paint: Paint<&'static str>| {
                    let calls = SENTINEL_CALLS.with(|c| c.borrow().clone().unwrap());
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        match n {
                            0 => Ok(FeedPage::ending_at(vec!["s1"], |_| 100, Some(true))),
                            1 => Err("later page failed".to_string()),
                            _ => Ok(FeedPage::ending_at(vec!["s2"], |_| 50, Some(true))),
                        }
                    }
                },
                |item: &&'static str| *item,
                PagingMode::Sentinel,
            );
            SENTINEL_SCROLL.with(|s| *s.borrow_mut() = Some(feed.scroll_active));
            SENTINEL_LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            SENTINEL_LOADING_MORE.with(|s| *s.borrow_mut() = Some(feed.loading_more));
            SENTINEL_ERR.with(|s| *s.borrow_mut() = Some(feed.load_more_error));
            SENTINEL_LOAD_MORE.with(|s| *s.borrow_mut() = Some(feed.load_more));
            SENTINEL_RETRY.with(|s| *s.borrow_mut() = Some(feed.retry_load_more));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(SentinelApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, reset_globals);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let loading = || SENTINEL_LOADING.with(|s| *s.borrow().unwrap().peek());
        let loading_more = || SENTINEL_LOADING_MORE.with(|s| *s.borrow().unwrap().peek());
        let scroll = || SENTINEL_SCROLL.with(|s| *s.borrow().unwrap().peek());
        let err = || SENTINEL_ERR.with(|s| s.borrow().unwrap().peek().clone());

        assert!(drive_until(&mut vdom, || !loading() && scroll()).await);

        // Trigger failing page 2 -> scroll_active flips to false.
        runtime.in_scope(ScopeId::ROOT, || {
            SENTINEL_LOAD_MORE.with(|s| s.borrow().unwrap().call(()));
        });
        assert!(drive_until(&mut vdom, || !loading_more() && err().is_some() && !scroll()).await);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Direct load_more while error is set must return early without fetching.
        runtime.in_scope(ScopeId::ROOT, || {
            SENTINEL_LOAD_MORE.with(|s| s.borrow().unwrap().call(()));
        });
        for _ in 0..5 {
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // retry_load_more clears the error, fetches page 2, and re-enables scroll_active.
        runtime.in_scope(ScopeId::ROOT, || {
            SENTINEL_RETRY.with(|s| s.borrow().unwrap().call(()));
        });
        assert!(
            drive_until(&mut vdom, || !loading_more()
                && calls.load(Ordering::SeqCst) == 3
                && err().is_none()
                && scroll())
            .await
        );
    }

    /// H2.3: `Paint::if_current` drops superseded side effects, and `settled`
    /// stays `false` before readiness settles or on error.
    #[tokio::test]
    async fn h2_3_paint_if_current_and_settled_gating() {
        let _guard = HOOK_TEST_LOCK.lock().await;

        thread_local! {
            static PARAM: RefCell<Option<Signal<&'static str>>> = const { RefCell::new(None) };
            static SIDE: RefCell<Option<Signal<&'static str>>> = const { RefCell::new(None) };
            static READY: RefCell<Option<Memo<bool>>> = const { RefCell::new(None) };
            static SETTLED: RefCell<Option<ReadSignal<bool>>> = const { RefCell::new(None) };
            static LOADING: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
            static SLOW_GATE: RefCell<Option<Arc<tokio::sync::Notify>>> = const { RefCell::new(None) };
        }
        let slow_gate = Arc::new(tokio::sync::Notify::new());
        SLOW_GATE.with(|g| *g.borrow_mut() = Some(slow_gate.clone()));

        #[component]
        fn SideEffectApp() -> Element {
            let param = use_signal(|| "following");
            let side = use_signal(|| "init");
            PARAM.with(|s| *s.borrow_mut() = Some(param));
            SIDE.with(|s| *s.borrow_mut() = Some(side));
            let current = *param.read();
            let feed = use_paginated_feed(
                current,
                || true,
                move |p: &'static str, _until, paint: Paint<&'static str>| {
                    let mut side = side;
                    let gate = SLOW_GATE.with(|g| g.borrow().clone().unwrap());
                    async move {
                        if p == "following" {
                            gate.notified().await;
                        }
                        paint.if_current(|| side.set(p));
                        Ok(FeedPage::ending_at(vec![p], |_| 10, Some(false)))
                    }
                },
                |item: &&'static str| *item,
            );
            READY.with(|s| *s.borrow_mut() = Some(feed.ready));
            SETTLED.with(|s| *s.borrow_mut() = Some(feed.settled));
            LOADING.with(|s| *s.borrow_mut() = Some(feed.loading));
            rsx! { div {} }
        }

        let mut vdom = VirtualDom::new(SideEffectApp);
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, || {
            reset_globals();
            // Simulate signer still restoring: client initialized, signer required, no signer yet.
            *auth_store::AUTH_STATE.write() = auth_store::AuthState {
                pubkey: Some("pubkey-a".to_string()),
                is_authenticated: true,
                login_method: Some(auth_store::LoginMethod::PrivateKey),
            };
            *nostr_client::HAS_SIGNER.write() = false;
        });
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);

        let ready = || READY.with(|s| *s.borrow().unwrap().peek());
        let settled = || SETTLED.with(|s| *s.borrow().unwrap().peek());
        let loading = || LOADING.with(|s| *s.borrow().unwrap().peek());
        let side = || SIDE.with(|s| *s.borrow().unwrap().peek());

        // Pre-readiness: neither ready nor settled.
        assert!(!ready());
        assert!(!settled());
        assert!(!loading());

        // Signer lands -> ready flips true, first request ("following") starts and blocks on slow_gate.
        runtime.in_scope(ScopeId::ROOT, || {
            *nostr_client::HAS_SIGNER.write() = true;
        });
        assert!(drive_until(&mut vdom, || ready() && loading() && !settled()).await);

        // User switches to "global" while "following" is still blocked -> "global" finishes and sets side.
        runtime.in_scope(ScopeId::ROOT, || {
            PARAM.with(|s| s.borrow().unwrap().set("global"));
        });
        assert!(drive_until(&mut vdom, || !loading() && settled() && side() == "global").await);

        // Now release the superseded "following" request -> its `paint.if_current` must NOT overwrite `side`.
        slow_gate.notify_one();
        for _ in 0..5 {
            vdom.process_events();
            vdom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(side(), "global");
    }
}
