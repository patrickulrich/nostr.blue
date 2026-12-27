//! Reactive one-shot fetches gated on client + signer + relay readiness.
//!
//! The gate is evaluated on every (re-)run of the resource and the fetch
//! future is constructed only once it passes (R7): the fetcher closure is
//! kept behind a shared handle and invoked inside the resource future, after
//! the gates, instead of being called eagerly before them.
use crate::stores::nostr_client;
use dioxus::prelude::*;
use std::future::Future;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub enum NostrResourceState<T> {
    Initializing,
    AuthRequired,
    Loading,
    Loaded(T),
    Error(String),
}

pub struct UseNostrResource<T: 'static> {
    state: Memo<NostrResourceState<T>>,
    resource: Resource<NostrResourceState<T>>,
}

impl<T: 'static + Clone + PartialEq> UseNostrResource<T> {
    pub fn state(&self) -> Memo<NostrResourceState<T>> {
        self.state
    }

    pub fn restart(&mut self) {
        self.resource.restart();
    }

    pub fn is_loading(&self) -> bool {
        matches!(&*self.state.read(), NostrResourceState::Loading)
    }
}

/// What a resource run should do. Pure — unit-testable without a runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceGate {
    /// Gates passed: construct and run the fetcher.
    Fetch,
    /// The client is still booting, or the boot-time session restore has not
    /// returned (a signer may still attach — never conclude "signed out" in
    /// that window).
    Initializing,
    /// No signer and no restore pending: an authenticated fetch is impossible.
    AuthRequired,
    /// Signed in, but the user's NIP-65 relays are not applied to the pool
    /// yet — fetching now would hit the default relays only (R7).
    Loading,
}

/// Pure readiness gate for an authenticated fetch (R7).
///
/// `relays_applied` is a first-class input: a signed-in user whose relay
/// list has not been applied yet must NOT fetch (the REQ would only reach
/// the bootstrap defaults and render as "No posts yet"); the resource stays
/// `Loading` and re-runs when `USER_RELAYS_APPLIED` flips.
pub(crate) fn resource_gate(
    client_ready: bool,
    has_signer: bool,
    auth_restoring: bool,
    relays_applied: bool,
) -> ResourceGate {
    if !client_ready || auth_restoring {
        return ResourceGate::Initializing;
    }
    if !has_signer {
        return ResourceGate::AuthRequired;
    }
    if !relays_applied {
        return ResourceGate::Loading;
    }
    ResourceGate::Fetch
}

/// Pure gate for the public (unauthenticated) variant: only the client
/// matters. `auth_restoring` is deliberately NOT an input — public content
/// must not wait for a stored session to come back.
pub(crate) fn public_resource_gate(client_ready: bool) -> ResourceGate {
    if client_ready {
        ResourceGate::Fetch
    } else {
        ResourceGate::Initializing
    }
}

/// Snapshot of the authenticated gate's signals. Call from inside the
/// resource's future-fn so the resource re-runs whenever one of them flips.
fn read_gate_signals() -> (bool, bool, bool, bool) {
    // Subscribe to `NOSTR_CLIENT` so client rebuilds (login/logout/proxy switch)
    // automatically restart active resources against the new pool.
    let _client_sub = nostr_client::NOSTR_CLIENT.read();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let auth_restoring = *crate::stores::user_prefs::AUTH_RESTORING.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    (client_ready, has_signer, auth_restoring, relays_applied)
}

/// Shared handle over the user's fetcher so the resource future can invoke
/// it lazily (after the gates) while the `FnMut` future-fn stays callable on
/// every re-run. `Arc<Mutex<_>>` to match the callback pattern in
/// `use_relay_subscription.rs`; the fetcher is not `Send`.
type LazyFetcher<F> = Arc<Mutex<Box<dyn FnMut() -> F>>>;

#[allow(clippy::arc_with_non_send_sync)]
fn lazy_fetcher<F>(fetcher: impl FnMut() -> F + 'static) -> LazyFetcher<F> {
    Arc::new(Mutex::new(Box::new(fetcher)))
}

/// Body of the resource future once the gate signals have been evaluated
/// synchronously inside `use_resource`'s outer closure. Constructing `fut`
/// synchronously when `gate == ResourceGate::Fetch` ensures reactive reads
/// inside `fetcher` (such as `use_fetcher_for`'s `latest()`) subscribe the
/// resource to dependency updates.
async fn run_gated<T, F>(gate: ResourceGate, fut: Option<F>) -> NostrResourceState<T>
where
    T: 'static,
    F: Future<Output = Result<T, String>>,
{
    match (gate, fut) {
        (ResourceGate::Fetch, Some(fut)) => match fut.await {
            Ok(d) => NostrResourceState::Loaded(d),
            Err(e) => NostrResourceState::Error(e),
        },
        (ResourceGate::Initializing, _) => NostrResourceState::Initializing,
        (ResourceGate::AuthRequired, _) => NostrResourceState::AuthRequired,
        (ResourceGate::Loading, _) | (ResourceGate::Fetch, None) => NostrResourceState::Loading,
    }
}

pub fn use_nostr_resource<T, F>(
    fetcher: impl FnMut() -> F + 'static,
) -> UseNostrResource<T>
where
    T: 'static + Clone + PartialEq,
    F: Future<Output = Result<T, String>> + 'static,
{
    let fetcher = lazy_fetcher(fetcher);
    let resource = use_resource(move || {
        // Reactive reads: any flip restarts the resource (Dioxus cancels the
        // old task, which drops the in-flight fetch future).
        let (client_ready, has_signer, auth_restoring, relays_applied) = read_gate_signals();
        let gate = resource_gate(client_ready, has_signer, auth_restoring, relays_applied);
        let fut = if gate == ResourceGate::Fetch {
            Some((fetcher.lock().unwrap_or_else(|e| e.into_inner()))())
        } else {
            None
        };
        async move { run_gated(gate, fut).await }
    });
    use_resource_state(resource)
}

pub fn use_nostr_resource_public<T, F>(
    fetcher: impl FnMut() -> F + 'static,
) -> UseNostrResource<T>
where
    T: 'static + Clone + PartialEq,
    F: Future<Output = Result<T, String>> + 'static,
{
    let fetcher = lazy_fetcher(fetcher);
    let resource = use_resource(move || {
        let _client_sub = nostr_client::NOSTR_CLIENT.read();
        let gate = public_resource_gate(*nostr_client::CLIENT_INITIALIZED.read());
        let fut = if gate == ResourceGate::Fetch {
            Some((fetcher.lock().unwrap_or_else(|e| e.into_inner()))())
        } else {
            None
        };
        async move { run_gated(gate, fut).await }
    });
    use_resource_state(resource)
}

/// Like [`use_nostr_resource_public`], for a fetch that depends on a value
/// the component receives as a plain prop — a route parameter.
///
/// A prop is not a signal: a closure keeps the value of the render that
/// created it. This reads the dependency on every render and hands its
/// current value to `fetcher` on every run, so the fetch restarts when it
/// changes — and the run for the old value is cancelled with it, so its
/// answer cannot land on the new page.
pub fn use_nostr_resource_public_for<D, T, F>(
    dependency: D,
    fetcher: impl FnMut(D::Out) -> F + 'static,
) -> UseNostrResource<T>
where
    D: Dependency,
    T: 'static + Clone + PartialEq,
    F: Future<Output = Result<T, String>> + 'static,
{
    use_nostr_resource_public(use_fetcher_for(dependency, fetcher))
}

/// The future-fn of a resource that follows `dependency`: each run calls
/// `fetcher` with the dependency's current value, read through a signal the
/// render updates — which is what makes the resource re-run.
fn use_fetcher_for<D, F>(
    dependency: D,
    mut fetcher: impl FnMut(D::Out) -> F + 'static,
) -> impl FnMut() -> F + 'static
where
    D: Dependency,
    F: 'static,
{
    let mut latest = use_reactive(dependency, |dependency| dependency);
    move || fetcher(latest())
}

/// Derive the memoized state from the resource (hook: `use_memo`).
fn use_resource_state<T: 'static + Clone + PartialEq>(
    resource: Resource<NostrResourceState<T>>,
) -> UseNostrResource<T> {
    let state = use_memo(move || match &*resource.read() {
        None => NostrResourceState::Loading,
        Some(s) => s.clone(),
    });
    UseNostrResource { state, resource }
}

#[cfg(test)]
mod tests {
    use super::{public_resource_gate, use_fetcher_for, resource_gate, ResourceGate};
    use dioxus::prelude::*;
    use std::cell::{Cell, RefCell};

    /// R7 regression: a signed-in user whose relay list is not applied yet
    /// must not fetch — the old hook only gated on the client and signer.
    #[test]
    fn signed_in_waits_for_user_relays() {
        assert_eq!(resource_gate(true, true, false, false), ResourceGate::Loading);
        assert_eq!(resource_gate(true, true, false, true), ResourceGate::Fetch);
    }

    #[test]
    fn signed_out_is_auth_required_once_restore_finished() {
        assert_eq!(resource_gate(true, false, false, false), ResourceGate::AuthRequired);
        // A stale `applied` flag from a previous session changes nothing.
        assert_eq!(resource_gate(true, false, false, true), ResourceGate::AuthRequired);
    }

    /// Boot window: never conclude "signed out" while the session restore is
    /// still running — a stored signer may still attach.
    #[test]
    fn boot_restore_window_is_initializing() {
        assert_eq!(resource_gate(true, false, true, false), ResourceGate::Initializing);
        // A signed-in user waits for the restore too (relays are applied after it).
        assert_eq!(resource_gate(true, true, true, false), ResourceGate::Initializing);
        assert_eq!(resource_gate(true, true, true, true), ResourceGate::Initializing);
    }

    #[test]
    fn client_not_ready_is_initializing() {
        assert_eq!(resource_gate(false, false, false, false), ResourceGate::Initializing);
        assert_eq!(resource_gate(false, true, false, true), ResourceGate::Initializing);
    }

    /// Order of the gates: client, restore, signer, relays.
    #[test]
    fn login_sequence_drives_the_gate() {
        // Boot.
        assert_eq!(resource_gate(false, false, true, false), ResourceGate::Initializing);
        // Client up, restore running.
        assert_eq!(resource_gate(true, false, true, false), ResourceGate::Initializing);
        // Restore finished, no stored session.
        assert_eq!(resource_gate(true, false, false, false), ResourceGate::AuthRequired);
        // User logs in: signer attached, relays pending.
        assert_eq!(resource_gate(true, true, false, false), ResourceGate::Loading);
        // Relays applied.
        assert_eq!(resource_gate(true, true, false, true), ResourceGate::Fetch);
        // Logout: applied flag reset by set_read_only.
        assert_eq!(resource_gate(true, false, false, false), ResourceGate::AuthRequired);
    }

    /// Public fetches only wait for the client — never for a session.
    #[test]
    fn public_gate_only_needs_the_client() {
        assert_eq!(public_resource_gate(false), ResourceGate::Initializing);
        assert_eq!(public_resource_gate(true), ResourceGate::Fetch);
    }

    thread_local! {
        /// What value each run of the probe's fetch saw, in order.
        static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static ID: Cell<Option<Signal<String>>> = const { Cell::new(None) };
    }

    /// A page that fetches for its `id` prop — a plain `String`, as a route
    /// parameter arrives.
    #[component]
    fn Probe(id: String) -> Element {
        let fetched = use_resource(use_fetcher_for(&id, |id: String| async move {
            SEEN.with_borrow_mut(|seen| seen.push(id));
        }));
        rsx! {
            div { "{fetched.state():?} {id}" }
        }
    }

    fn App() -> Element {
        let id = use_signal(|| "a".to_string());
        ID.with(|slot| slot.set(Some(id)));
        rsx! {
            Probe { id: id() }
        }
    }

    /// A prop is not a signal: a closure keeps the value of the render that
    /// created it. `use_fetcher_for` hands the fetch the current one — and only a
    /// change restarts it.
    #[test]
    fn a_fetch_follows_its_dependency() {
        SEEN.with_borrow_mut(|seen| seen.clear());
        let mut vdom = VirtualDom::new(App);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(SEEN.with_borrow(|seen| seen.clone()), ["a"]);

        // The same prop again: nothing to do.
        ID.with(|slot| slot.get().unwrap().set("a".to_string()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(SEEN.with_borrow(|seen| seen.clone()), ["a"], "an unchanged prop does not fetch again");

        ID.with(|slot| slot.get().unwrap().set("b".to_string()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(SEEN.with_borrow(|seen| seen.clone()), ["a", "b"], "a changed prop is fetched for");
    }

    #[component]
    fn PublicForProbe(id: String) -> Element {
        let fetched = super::use_nostr_resource_public_for(&id, |id: String| async move {
            SEEN.with_borrow_mut(|seen| seen.push(id.clone()));
            Ok(id)
        });
        rsx! {
            div { "{fetched.state():?} {id}" }
        }
    }

    fn PublicForApp() -> Element {
        let id = use_signal(|| "first".to_string());
        ID.with(|slot| slot.set(Some(id)));
        rsx! {
            PublicForProbe { id: id() }
        }
    }

    /// Regression test (C-16): `use_nostr_resource_public_for` must construct
    /// the fetcher synchronously inside `use_resource`'s outer closure so
    /// changing route-parameter props restarts the fetch.
    #[test]
    fn public_for_refetches_when_route_param_changes() {
        SEEN.with_borrow_mut(|seen| seen.clear());
        let mut vdom = VirtualDom::new(PublicForApp);
        vdom.in_runtime(|| {
            *crate::stores::nostr_client::CLIENT_INITIALIZED.write() = true;
        });
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(SEEN.with_borrow(|seen| seen.clone()), ["first"]);

        ID.with(|slot| slot.get().unwrap().set("second".to_string()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(
            SEEN.with_borrow(|seen| seen.clone()),
            ["first", "second"],
            "use_nostr_resource_public_for must re-run when dependency changes"
        );
    }
}
