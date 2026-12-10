//! A feed that pages backwards through time: the shell every such page had
//! written for itself — the readiness gates, the stale guard, the reset
//! that re-attaches the scroll observer, the deduplicating append, and the
//! sentinel. A page says what it holds, where the next one starts, and —
//! where its feed knows — whether one follows; the route says what a page
//! is for its own feed, and what it depends on.
//!
//! The first page loads when what it depends on changes or the reader
//! refreshes. A readiness flag flipping does not load it again: it only
//! decides whether the load may start.

use crate::hooks::use_infinite_scroll_with_generation;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::future::Future;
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
}

impl<T> FeedPage<T> {
    /// A page of a feed that serves fixed-size pages: another follows while
    /// a page comes back full, and starts after its last item.
    pub fn sized(items: Vec<T>, after: impl Fn(&T) -> u64, page_size: usize) -> Self {
        let full = items.len() >= page_size;
        Self::ending_at(items, after, Some(full))
    }

    /// A page of a feed that ends at its first empty page.
    pub fn until_empty(items: Vec<T>, after: impl Fn(&T) -> u64) -> Self {
        Self::ending_at(items, after, None)
    }

    /// A page whose next one starts after its last item, with the feed's
    /// own word on whether there is one.
    pub fn ending_at(items: Vec<T>, after: impl Fn(&T) -> u64, more: Option<bool>) -> Self {
        let next = items.last().map(after);
        Self { items, next, more }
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
/// (replacing it for the first page, appending for the next), and the page
/// the fetch returns is merged into it without repeating what was painted.
#[derive(Clone)]
pub struct Paint<T: 'static> {
    sink: Rc<dyn Fn(Vec<T>)>,
}

impl<T: 'static> Paint<T> {
    /// Show `items` now. Nothing happens once the request they belong to
    /// has been superseded.
    pub fn call(&self, items: Vec<T>) {
        (self.sink)(items);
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

/// A feed paging backwards: its items, its state, and what asks for more.
pub struct PaginatedFeed<T: 'static> {
    pub items: Signal<Vec<T>>,
    /// The first page is on its way.
    pub loading: Signal<bool>,
    /// The next page is on its way.
    pub loading_more: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub has_more: Signal<bool>,
    /// Load the first page again.
    pub refresh: Callback<()>,
    /// The id of the sentinel element at the end of the list.
    pub sentinel_id: String,
    /// The list's generation: bump it after replacing the list from outside
    /// the hook (a filter of its own), so the scroll observer finds the new
    /// sentinel.
    pub list_generation: StaleGuard,
}

/// The feed whose pages `fetch` reads: the first page when `params` — a
/// prop, or a value read off a signal, taken by value on every render — or
/// a refresh changes, and the next when the reader reaches the end of the
/// list. `ready` gates the first load (the client must be up besides).
/// `key` tells two items apart, so a page never repeats what the list
/// holds. An answer that lands after the question was superseded is
/// dropped. A fetch that has items before it is done (a cached page) paints
/// them through its third argument.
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
    let items = use_signal(Vec::<T>::new);
    let loading = use_signal(|| false);
    let loading_more = use_signal(|| false);
    let error = use_signal(|| None::<String>);
    let has_more = use_signal(|| true);
    let next = use_signal(|| None::<u64>);
    let request = use_stale_guard();
    let refresh_request = use_stale_guard();
    let list_generation = use_stale_guard();
    // What the first page on screen was loaded for: its parameters and the
    // refresh that asked for it.
    let loaded_for = use_signal(|| Option::<(P, u64)>::None);

    // Tracked, so the page reloads when any of them moves.
    let ready = ready();
    let refreshed = refresh_request.track();
    let fetch_first = fetch.clone();
    use_effect(use_reactive(
        (&params, &ready, &refreshed),
        move |(params, ready, refreshed)| {
            if !ready || !*nostr_client::CLIENT_INITIALIZED.read() {
                return;
            }
            // Written through copies: this closure runs again.
            let (mut loaded_for, mut loading, mut loading_more) = (loaded_for, loading, loading_more);
            let (mut error, mut has_more, mut next) = (error, has_more, next);
            if loaded_for.peek().as_ref() == Some(&(params.clone(), refreshed)) {
                // Only a readiness flag moved: the page is the one already shown.
                return;
            }
            loaded_for.set(Some((params.clone(), refreshed)));
            loading.set(true);
            error.set(None);
            has_more.set(true);
            next.set(None);
            loading_more.set(false);
            // The list is replaced — its sentinel with it — while `has_more`
            // stays true: the scroll observer must find the new one.
            list_generation.bump();
            let current = request.bump();
            // Copies for the task: it outlives this run of the effect.
            let (mut items, mut has_more, mut next, mut loading, mut error) =
                (items, has_more, next, loading, error);
            let fetch_first = fetch_first.clone();
            let key = key;
            let paint = Paint {
                sink: Rc::new(move |shown: Vec<T>| {
                    if request.is_stale(current) {
                        return;
                    }
                    let mut items = items;
                    items.set(shown);
                }),
            };
            spawn(async move {
                let page = fetch_first(params, None, paint).await;
                if request.is_stale(current) {
                    return;
                }
                match page {
                    Ok(page) => {
                        let (more_follows, page_next) = (page.more_follows(), page.next);
                        has_more.set(more_follows);
                        next.set(page_next);
                        let fresh = without_repeats(&items.peek(), page.items, &key);
                        items.write().extend(fresh);
                    }
                    Err(e) => error.set(Some(e)),
                }
                loading.set(false);
            });
        },
    ));

    let load_more = use_callback(move |()| {
        if *loading.peek() || *loading_more.peek() || !*has_more.peek() {
            return;
        }
        let Some(cursor) = *next.peek() else {
            return;
        };
        // The feed the first page was loaded for — it is still this one, or
        // its reload is about to retire what this would add.
        let Some((params, _)) = loaded_for.peek().clone() else {
            return;
        };
        // Copies for the task: a callback is called again.
        let (mut items, mut has_more, mut next, mut loading_more) =
            (items, has_more, next, loading_more);
        loading_more.set(true);
        let current = request.bump();
        let fetch = fetch.clone();
        let key = key;
        let paint = Paint {
            sink: Rc::new(move |shown: Vec<T>| {
                if request.is_stale(current) {
                    return;
                }
                let mut items = items;
                let fresh = without_repeats(&items.peek(), shown, &key);
                items.write().extend(fresh);
            }),
        };
        spawn(async move {
            let page = fetch(params, Some(cursor), paint).await;
            if request.is_stale(current) {
                return;
            }
            match page {
                Ok(page) => {
                    let (more_follows, page_next) = (page.more_follows(), page.next);
                    let fresh = without_repeats(&items.peek(), page.items, &key);
                    // A page that added nothing and did not move the cursor
                    // is going in circles: the feed ends here.
                    let going_in_circles = fresh.is_empty() && page_next == Some(cursor);
                    has_more.set(more_follows && !going_in_circles);
                    next.set(page_next);
                    items.write().extend(fresh);
                }
                Err(e) => log::error!("Failed to load the next page: {}", e),
            }
            loading_more.set(false);
        });
    });

    let refresh = use_callback(move |()| {
        refresh_request.bump();
    });
    let sentinel_id = use_infinite_scroll_with_generation(
        move || load_more.call(()),
        has_more,
        loading_more,
        list_generation,
    );

    PaginatedFeed {
        items,
        loading,
        loading_more,
        error,
        has_more,
        refresh,
        sentinel_id,
        list_generation,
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
