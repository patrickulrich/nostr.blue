//! Regression tests for Dioxus 0.7 `Props::memoize` with `Option<EventHandler>`
//! across `if / else` branches that share an identical `Template`.
//!
//! In `dioxus-core 0.7.10`, when a bare component with an `Option<EventHandler>`
//! prop (such as `dioxus_router::Link`'s `onclick`) is rendered in an `if / else`
//! where one branch omits the handler (`None`) and the other passes a closure
//! (`Some(cb)` owned by `PropsWithOwner.owner`), `Props::memoize` executes
//! `self.onclick = new.onclick` on the `None -> Some` transition and then drops
//! `new`'s `Owner`. On the next re-render (`Some -> Some`), `old_handler.__point_to`
//! panics at `dioxus-core/src/events.rs:556` with `Dropped(ValueDroppedError)`.

use dioxus::prelude::*;
use std::cell::Cell;

thread_local! {
    static TEST_AUTH: Cell<bool> = const { Cell::new(false) };
    static TEST_TICK: Cell<u32> = const { Cell::new(0) };
}

#[component]
fn DummyLink(
    label: &'static str,
    #[props(default)] onclick: Option<EventHandler<()>>,
) -> Element {
    let _ = onclick;
    rsx! { span { "{label}" } }
}

#[component]
fn AsymmetricBranchHost() -> Element {
    let authed = TEST_AUTH.with(Cell::get);
    let tick = TEST_TICK.with(Cell::get);
    // On Render 4 (after Render 2's dropped `onclick` box was returned to the
    // generational-box free list by Render 3), allocate a fresh box first so
    // the new `onclick` gets a different storage slot — reproducing the real-app
    // `ValueDroppedError` at `dioxus-core/src/events.rs:556` instead of
    // same-slot `RefCell` aliasing.
    if tick >= 2 {
        let _reclaim_slot = EventHandler::new(move |_: ()| {});
    }
    rsx! {
        div {
            if authed {
                DummyLink {
                    label: "DMs",
                    onclick: move |_| {},
                }
            } else {
                DummyLink {
                    label: "Settings",
                }
            }
        }
    }
}

#[component]
fn SymmetricCallbackHost() -> Element {
    let authed = TEST_AUTH.with(Cell::get);
    let _tick = TEST_TICK.with(Cell::get);
    let on_nav = use_callback(move |_: ()| {});
    rsx! {
        div {
            if authed {
                DummyLink {
                    label: "DMs",
                    onclick: on_nav,
                }
            } else {
                DummyLink {
                    label: "Settings",
                    onclick: on_nav,
                }
            }
        }
    }
}

#[test]
#[should_panic(expected = "ValueDroppedError")]
fn reproduces_dioxus_07_asymmetric_optional_callback_drop_panic() {
    TEST_AUTH.with(|a| a.set(false));
    TEST_TICK.with(|t| t.set(0));
    let mut dom = VirtualDom::new(AsymmetricBranchHost);
    dom.rebuild_in_place();

    // Render 2: None -> Some (moves closure owned by Render 2's new_props.owner into self;
    // Render 2's VNode stays in `last_rendered_node` until Render 3 replaces it!)
    TEST_AUTH.with(|a| a.set(true));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);

    // Render 3: Some -> Some (succeeds while Render 2's VNode is still alive, then drops
    // Render 2's VNode — which drops `owner_2` and invalidates `self.onclick`'s box!)
    TEST_TICK.with(|t| t.set(1));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);

    // Render 4: Some -> Some (old_handler.__point_to panics on dropped owner_2!)
    TEST_TICK.with(|t| t.set(2));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);
}

#[test]
fn symmetric_use_callback_survives_auth_flip_and_rerenders() {
    TEST_AUTH.with(|a| a.set(false));
    TEST_TICK.with(|t| t.set(0));
    let mut dom = VirtualDom::new(SymmetricCallbackHost);
    dom.rebuild_in_place();

    TEST_AUTH.with(|a| a.set(true));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);

    for tick in 1..=5 {
        TEST_TICK.with(|t| t.set(tick));
        dom.mark_dirty(ScopeId::APP);
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
    }

    // Also survive flipping back to false and true again.
    TEST_AUTH.with(|a| a.set(false));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);

    TEST_AUTH.with(|a| a.set(true));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);

    TEST_TICK.with(|t| t.set(99));
    dom.mark_dirty(ScopeId::APP);
    dom.render_immediate(&mut dioxus::core::NoOpMutations);
}
