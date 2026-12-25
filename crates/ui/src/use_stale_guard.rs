//! A request stamp for anything whose answer can arrive after the question
//! was superseded: a route that refetches when its parameter changes, a
//! modal that loads on open, a search box that debounces.
//!
//! Take a stamp before the work starts (`bump`), and when an answer comes
//! back, drop it if the stamp is no longer the current one (`is_stale`). The
//! guard is a `Copy` handle over one signal; it needs no `mut` binding and
//! can be moved into any number of tasks.
//!
//! Two ways to read the current stamp, and the difference is the point of
//! having both: [`StaleGuard::current`] is untracked, for a task that
//! compares; [`StaleGuard::track`] subscribes the reading scope, for an
//! effect, a resource or a component body that is meant to run again when
//! the guard is bumped.
//!
//! ```ignore
//! let guard = use_stale_guard();
//! use_effect(move || {
//!     let id = props.id();
//!     let stamp = guard.bump();
//!     spawn(async move {
//!         let data = load(id).await;
//!         if guard.is_stale(stamp) { return; }
//!         loaded.set(data);
//!     });
//! });
//! ```

use dioxus::prelude::*;

#[derive(Clone, Copy)]
pub struct StaleGuard {
    generation: Signal<u64>,
}

pub fn use_stale_guard() -> StaleGuard {
    let generation = use_signal(|| 0u64);
    StaleGuard { generation }
}

impl StaleGuard {
    pub fn bump(&self) -> u64 {
        // `Signal::write` takes `&mut self`; the handle is `Copy`, so the
        // write goes through a mutable copy of it.
        let mut generation = self.generation;
        let next = generation.peek().wrapping_add(1);
        *generation.write() = next;
        next
    }

    /// Like [`bump`](Self::bump), returning `None` instead of panicking if the
    /// owning scope has already been dropped (e.g. from a DOM observer callback).
    #[allow(dead_code)]
    pub fn try_bump(&self) -> Option<u64> {
        let mut generation = self.generation;
        let mut guard = generation.try_write().ok()?;
        let next = guard.wrapping_add(1);
        *guard = next;
        Some(next)
    }

    /// The current stamp, without invalidating existing tokens. Lets a caller
    /// capture the stamp (a pagination task, say) and later discard its
    /// results with [`is_stale`](Self::is_stale) after a later bump.
    pub fn current(&self) -> u64 {
        *self.generation.peek()
    }

    /// The current stamp, read so that the scope reading it becomes a
    /// dependent of the guard: an effect, a resource or a component body
    /// that calls this runs again when a later [`bump`](Self::bump) happens.
    /// [`current`](Self::current) is the plain read, for a task that only
    /// compares.
    pub fn track(&self) -> u64 {
        *self.generation.read()
    }

    pub fn is_stale(&self, token: u64) -> bool {
        !self.generation.try_peek().is_ok_and(|g| *g == token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_runtime(body: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, body);
    }

    /// A stamp is never the current one once a later bump has happened, and
    /// a bump always moves to a value no earlier stamp holds. (This was the
    /// QR animation's own `next_generation` test.)
    #[test]
    fn a_bump_retires_every_earlier_stamp() {
        in_runtime(|| {
            let guard = guard();
            let first = guard.bump();
            assert_eq!(guard.current(), first);
            assert!(!guard.is_stale(first));
            let second = guard.bump();
            assert_ne!(first, second);
            assert!(guard.is_stale(first));
            assert!(!guard.is_stale(second));
        });
    }

    /// Reading the current stamp does not retire anything: a caller may
    /// capture it and be told later that it went stale.
    #[test]
    fn reading_the_current_stamp_invalidates_nothing() {
        in_runtime(|| {
            let guard = guard();
            let stamp = guard.bump();
            assert_eq!(guard.current(), stamp);
            let captured = guard.current();
            assert!(!guard.is_stale(captured));
            guard.bump();
            assert!(guard.is_stale(captured));
        });
    }

    /// `track` makes the reading effect a dependent of the guard, and
    /// `current` does not. (The difference is why both exist: an effect that
    /// only compares must not re-run on every bump, and one that is meant to
    /// — "reading this triggers the refetch" — must.)
    #[test]
    fn a_tracked_read_reruns_the_reading_effect_and_a_plain_read_does_not() {
        use std::cell::Cell;

        thread_local! {
            static BUMP_REQUESTS: Cell<Option<Signal<u32>>> = const { Cell::new(None) };
            static TRACKED_RUNS: Cell<u32> = const { Cell::new(0) };
            static PLAIN_RUNS: Cell<u32> = const { Cell::new(0) };
        }

        #[allow(non_snake_case)]
        fn App() -> Element {
            let bump_requests = use_signal(|| 0u32);
            BUMP_REQUESTS.with(|slot| slot.set(Some(bump_requests)));
            let guard = use_hook(guard);
            use_effect(move || {
                bump_requests();
                guard.bump();
            });
            use_effect(move || {
                let _seen = guard.track();
                TRACKED_RUNS.with(|runs| runs.set(runs.get() + 1));
            });
            use_effect(move || {
                let _seen = guard.current();
                PLAIN_RUNS.with(|runs| runs.set(runs.get() + 1));
            });
            rsx! {}
        }

        // Effects run on the pass after the one that queued them: render until
        // two passes in a row change nothing.
        fn settle(vdom: &mut VirtualDom, sink: &mut dioxus::dioxus_core::NoOpMutations) {
            let mut previous: Option<(u32, u32)> = None;
            for _ in 0..8 {
                vdom.render_immediate(sink);
                let now = (TRACKED_RUNS.get(), PLAIN_RUNS.get());
                if previous == Some(now) {
                    return;
                }
                previous = Some(now);
            }
            panic!("effects did not settle: {previous:?}");
        }

        let mut vdom = VirtualDom::new(App);
        // A new VirtualDom has not run its root component yet.
        vdom.rebuild_in_place();
        let mut sink = dioxus::dioxus_core::NoOpMutations;
        settle(&mut vdom, &mut sink);
        assert_eq!((TRACKED_RUNS.get(), PLAIN_RUNS.get()), (1, 1));

        for expected in 2..=3 {
            BUMP_REQUESTS.with(|slot| {
                let mut requests = slot.get().expect("the app stored its signal");
                requests += 1;
            });
            settle(&mut vdom, &mut sink);
            assert_eq!(TRACKED_RUNS.get(), expected, "the effect reading with `track` ran again");
            assert_eq!(PLAIN_RUNS.get(), 1, "the effect reading with `current` did not");
        }
    }

    /// The handle is `Copy`: every task that moved it sees the same stamps.
    #[test]
    fn copies_share_one_generation() {
        in_runtime(|| {
            let guard = guard();
            let moved = guard;
            let stamp = moved.bump();
            assert!(guard.is_stale(stamp - 1));
            assert!(!guard.is_stale(stamp));
        });
    }

    /// The guard the hook returns: one signal. (`dx check` reads a `use_*`
    /// call in a test as a hook called out of place, so the tests build the
    /// guard instead of asking the hook for it.)
    fn guard() -> StaleGuard {
        StaleGuard {
            generation: Signal::new(0u64),
        }
    }
}
