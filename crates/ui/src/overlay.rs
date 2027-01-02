//! What an overlay does for as long as it is shown. Both kinds of overlay —
//! a [`Modal`] and a [`Sheet`] — are a dialog on the primitive, and open
//! dialogs need three things of their own, because the primitive scopes each
//! of them to one sub-tree:
//!
//! * a layer — each overlay sits one `z-index` above the one opened before
//!   it, whatever kind each is;
//! * one rule for close requests — Escape, a press on the backdrop — which
//!   are for the top overlay only;
//! * a place to return focus to when the overlay goes away. The primitive
//!   does that itself when a dialog is *closed* while it stays mounted; a
//!   caller here takes its overlay out of the tree instead, so the overlay
//!   records the focused element when it is shown and gives focus back when
//!   it is unmounted — however it was closed.

use dioxus::document::Eval;
use dioxus::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One overlay being shown.
struct Layer {
    id: u64,
    /// The root element's `z-index`.
    z: usize,
    /// Whether this showing has already taken a close request ([`leave`]
    /// takes the entry, so a new showing starts clear).
    closing: Cell<bool>,
    /// Close callback invoked when an external dismissal trigger (e.g. Android
    /// hardware Back) asks to dismiss the topmost open overlay.
    on_close: Option<Callback<()>>,
    /// Whether this overlay blocks lower overlays from handling dismissal when
    /// it sits at the top of the stack (e.g. non-dismissible `Modal` / `Sheet`
    /// dialogs). Custom full-screen overlays mounted outside a `DialogRoot`
    /// without `on_close` leave this `false` so caller-managed back handlers
    /// can dismiss them directly.
    blocks_dismissal: bool,
}

thread_local! {
    /// The overlays being shown, the one opened first first.
    static SHOWN: RefCell<Vec<Layer>> = const { RefCell::new(Vec::new()) };
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
}

/// The `z-index` of an overlay's root: its own while it is on the stack, and
/// before that — on its first render — either its base or one above the
/// overlay opened before it, whichever is higher. A sheet keeps its place
/// above the page; a modal opened from that sheet goes above the sheet.
fn layer_z(id: u64, base: usize) -> usize {
    SHOWN.with(|shown| {
        let shown = shown.borrow();
        shown
            .iter()
            .find(|layer| layer.id == id)
            .map(|layer| layer.z)
            .unwrap_or_else(|| shown.last().map_or(base, |top| base.max(top.z + 1)))
    })
}

/// Clear the close request an overlay's showing has taken.
fn allow_close_again(id: u64) {
    SHOWN.with(|shown| {
        if let Some(layer) = shown.borrow().iter().find(|layer| layer.id == id) {
            layer.closing.set(false);
        }
    })
}

/// Put an overlay on the stack, and return its `z-index`.
fn enter(id: u64, base: usize, on_close: Option<Callback<()>>, blocks_dismissal: bool) -> usize {
    SHOWN.with(|shown| {
        let mut shown = shown.borrow_mut();
        let z = shown.last().map_or(base, |top| base.max(top.z + 1));
        shown.push(Layer {
            id,
            z,
            closing: Cell::new(false),
            on_close,
            blocks_dismissal: blocks_dismissal || on_close.is_some(),
        });
        z
    })
}

/// Update the close callback stored for an already-shown overlay.
fn update_close(id: u64, on_close: Option<Callback<()>>, blocks_dismissal: bool) {
    SHOWN.with(|shown| {
        if let Some(layer) = shown.borrow_mut().iter_mut().find(|layer| layer.id == id) {
            layer.on_close = on_close;
            layer.blocks_dismissal = blocks_dismissal || on_close.is_some();
        }
    });
}

/// Request dismissal of the topmost open `Modal` or `Sheet` on the overlay stack.
///
/// Returns `true` when the topmost overlay either handled the close request or
/// is a non-dismissible dialog blocking dismissal of any lower overlay behind
/// it. Returns `false` when the stack is empty or the top entry is a custom
/// non-dialog overlay whose dismissal is managed externally.
pub fn request_close_topmost() -> bool {
    let top_action = SHOWN.with(|shown| {
        shown
            .borrow()
            .last()
            .map(|top| (top.on_close, top.blocks_dismissal))
    });
    match top_action {
        Some((Some(cb), _)) => {
            cb.call(());
            true
        }
        Some((None, true)) => true,
        _ => false,
    }
}

/// Take an overlay off the stack.
fn leave(id: u64) {
    SHOWN.with(|shown| shown.borrow_mut().retain(|layer| layer.id != id));
}

/// Whether `id` is the top overlay: the one a close request is for.
fn is_top(id: u64) -> bool {
    SHOWN.with(|shown| shown.borrow().last().is_some_and(|layer| layer.id == id))
}

/// Take a close request for `id`: `true` when it is for this overlay — the
/// top one — and this showing has not taken one yet. For an overlay that
/// stays in the tree while closed, where returning focus asks again.
fn take_close_request(id: u64) -> bool {
    SHOWN.with(|shown| {
        let mut shown = shown.borrow_mut();
        let Some(top) = shown.last_mut() else {
            return false;
        };
        if top.id != id || top.closing.get() {
            return false;
        }
        top.closing.set(true);
        true
    })
}

/// An overlay's place among the ones being shown. Made once per overlay
/// component, by [`use_overlay`]; [`OverlayShown`] is rendered inside the
/// dialog, and puts it on the stack for exactly as long as the dialog is in
/// the tree.
#[derive(Clone, Copy, PartialEq)]
pub struct Overlay {
    id: u64,
    base_z: usize,
    /// Whether the overlay's dialog is in the tree.
    shown: Signal<bool>,
}

/// An overlay's place among the ones being shown, made once for the component
/// that called this — not on each of its renders, or every render would be a
/// new overlay: a new id, a new layer, a latch that forgets it has closed.
pub fn use_overlay(base_z: usize) -> Overlay {
    use_hook(|| Overlay::new(base_z))
}

impl Overlay {
    fn new(base_z: usize) -> Self {
        let id = NEXT_ID.with(|next| {
            let id = next.get();
            next.set(id.wrapping_add(1));
            id
        });
        Self {
            id,
            base_z,
            shown: Signal::new(false),
        }
    }

    /// The `z-index` for the overlay's root element.
    pub fn z_index(self) -> usize {
        layer_z(self.id, self.base_z)
    }

    /// Whether a close request — the primitive's, on Escape or a press
    /// outside the panel — is for this overlay: nothing is open above it.
    pub fn is_top(self) -> bool {
        is_top(self.id)
    }

    /// Take a close request for an overlay that stays in the tree while
    /// closed (a `Sheet`). `false` when it belongs to an overlay above this
    /// one, or this showing has already taken one: closing the dialog returns
    /// focus outside its panel, and the primitive reads that as another
    /// request.
    pub fn take_close_request(self) -> bool {
        take_close_request(self.id)
    }

    /// Let a closed-while-mounted overlay take a request again: its caller
    /// kept it open.
    pub fn allow_close_again(self) {
        allow_close_again(self.id);
    }
}

/// Put an overlay on the stack for as long as this is mounted.
#[component]
pub fn OverlayShown(
    overlay: Overlay,
    #[props(default)] on_close: Option<Callback<()>>,
    /// Explicit override for whether this overlay blocks dismissal of lower
    /// overlays (and external fallback handlers) when `on_close` is `None`.
    ///
    /// When `None`, defaults to `on_close.is_some() || in_dialog`. Set to
    /// `Some(true)` for non-dismissible full-screen overlays mounted outside a
    /// `DialogRoot` (such as the `App`-scope Privacy Lock screen).
    #[props(default)]
    blocks_dismissal: Option<bool>,
) -> Element {
    let (id, base_z, mut shown) = (overlay.id, overlay.base_z, overlay.shown);
    let in_dialog = crate::dialog::has_dialog_context();
    let effective_blocks_dismissal =
        blocks_dismissal.unwrap_or_else(|| on_close.is_some() || in_dialog);
    use_hook(|| {
        enter(id, base_z, on_close, effective_blocks_dismissal);
        shown.set(true);
    });
    update_close(id, on_close, effective_blocks_dismissal);
    use_drop(move || {
        leave(id);
        if let Ok(mut w) = shown.try_write() {
            *w = false;
        }
    });
    rsx! {}
}

// Sent when an overlay is shown, and answered when it goes away (`true`) or
// when the recording is replaced first (`false`). The element is recorded
// synchronously when the script starts, which is before the primitive's
// focus trap moves focus into the dialog: an ancestor's effect runs first.
const RETURN_FOCUS: &str = r#"
    if (window.__nostrBlueReturningFocus === undefined) {
        window.__nostrBlueReturningFocus = 0;
    }
    // An overlay that goes away in the same frame as this one is shown gives
    // focus back first; wait for it, so what is recorded here is the element
    // that will be behind this one.
    while (window.__nostrBlueReturningFocus > 0) {
        await new Promise((resolve) => setTimeout(resolve, 0));
    }
    const element = document.activeElement;
    if (!(await dioxus.recv())) {
        return;
    }
    window.__nostrBlueReturningFocus += 1;
    // The overlay is leaving the page in this frame; look once it has gone.
    await new Promise((resolve) => setTimeout(resolve, 0));
    window.__nostrBlueReturningFocus -= 1;
    const active = document.activeElement;
    if (element && element.isConnected && (active === document.body || active === null)) {
        element.focus();
    }
"#;

/// Give focus back when the overlay goes away. [`Overlay::shown`] drives it:
/// each time the overlay is shown, the focused element is recorded; when the
/// component is unmounted, the recording is answered. The effect sits in the
/// overlay component's own scope, which runs before its dialog's — so the
/// element is recorded before the primitive's focus trap moves focus into it.
pub fn use_focus_return(overlay: Overlay) {
    let recording = use_hook(|| Rc::new(RefCell::new(None::<Eval>)));
    let for_effect = recording.clone();
    use_effect(move || {
        let mut recording = for_effect.borrow_mut();
        if !(overlay.shown)() {
            // Overlay closed while remaining mounted: return focus now.
            if let Some(previous) = recording.take() {
                let _ = previous.send(true);
            }
            return;
        }
        // Shown again before the last recording was answered: that one must
        // not act.
        if let Some(previous) = recording.take() {
            let _ = previous.send(false);
        }
        *recording = Some(document::eval(RETURN_FOCUS));
    });
    let for_drop = recording.clone();
    use_drop(move || {
        if let Some(recording) = for_drop.borrow_mut().take() {
            let _ = recording.send(true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each overlay sits one above the one before it, from its own base.
    #[test]
    fn each_overlay_layers_above_the_one_before_it() {
        let a = enter_new(50);
        assert_eq!(a.1, 50);
        let b = enter_new(50);
        assert_eq!(b.1, 51);
        let c = enter_new(1000);
        assert_eq!(c.1, 1000, "a sheet keeps its place above the page");
        let d = enter_new(50);
        assert_eq!(d.1, 1001, "a modal opened from the sheet goes above it");
        assert_eq!(layer_z(a.0, 50), 50, "and keeps the layer it was given");
        for (id, _) in [a, b, c, d] {
            leave(id);
        }
        let e = enter_new(1000);
        assert_eq!(e.1, 1000, "a sheet opened after nothing else takes its base");
        let f = enter_new(50);
        assert_eq!(f.1, 1001);
        for (id, _) in [e, f] {
            leave(id);
        }
    }

    /// A close request is for the top overlay — and moves down to the one
    /// below once the top one has gone.
    #[test]
    fn a_close_request_is_for_the_top_overlay() {
        let (lower, _) = enter_new(50);
        let (outer, _) = enter_new(1000);
        assert!(!is_top(lower));
        assert!(is_top(outer), "whatever kind of overlay it is");
        leave(outer);
        assert!(is_top(lower), "with the upper one gone, the lower one is the top");
        leave(lower);
        assert!(!is_top(lower), "nothing shown is top of nothing");
    }

    /// For an overlay that stays in the tree while closed, a showing takes
    /// one request — until its caller keeps it open.
    #[test]
    fn a_sheet_takes_one_close_request_per_showing_unless_kept_open() {
        let (sheet, _) = enter_new(1000);
        assert!(take_close_request(sheet));
        assert!(!take_close_request(sheet), "returning focus asks again; that is not a second close");
        allow_close_again(sheet);
        assert!(take_close_request(sheet), "kept open by its caller, it takes the next one");
        leave(sheet);
        let (again, _) = enter_new(1000);
        assert_ne!(again, sheet);
        assert!(take_close_request(again), "shown again is a new showing");
        leave(again);
    }

    /// [`OverlayShown`] holds an overlay's place for exactly as long as it is
    /// mounted, and that is what `shown` reports. (What the `Modal` and the
    /// `Sheet` render inside the dialog: they leave the tree with it.)
    #[test]
    fn the_stack_holds_an_overlay_while_its_dialog_is_in_the_tree() {
        thread_local! {
            static LOWER: Cell<Option<Overlay>> = const { Cell::new(None) };
            static UPPER: Cell<Option<Overlay>> = const { Cell::new(None) };
            static SHOW_UPPER: Cell<Option<Signal<bool>>> = const { Cell::new(None) };
        }

        fn upper() -> Overlay {
            UPPER.with(|slot| slot.get().expect("the app made the upper overlay"))
        }

        fn lower() -> Overlay {
            LOWER.with(|slot| slot.get().expect("the app made the lower overlay"))
        }

        #[allow(non_snake_case)]
        fn UpperDialog() -> Element {
            // A component, so its overlay is made once for it.
            let overlay = use_overlay(50);
            UPPER.with(|slot| slot.set(Some(overlay)));
            rsx! { OverlayShown { overlay } }
        }

        #[allow(non_snake_case)]
        fn App() -> Element {
            let show_upper = use_signal(|| true);
            SHOW_UPPER.with(|slot| slot.set(Some(show_upper)));
            let lower_overlay = use_overlay(50);
            LOWER.with(|slot| slot.set(Some(lower_overlay)));
            rsx! {
                OverlayShown { overlay: lower_overlay }
                if show_upper() {
                    UpperDialog {}
                }
            }
        }

        let mut vdom = VirtualDom::new(App);
        // A new VirtualDom has not run its root component yet.
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);

        assert!(*lower().shown.peek(), "the lower dialog is in the tree");
        assert!(*upper().shown.peek());
        assert_eq!((lower().z_index(), upper().z_index()), (50, 51));
        assert!(!lower().is_top(), "a request is not for the lower overlay");
        assert!(upper().is_top());
        assert!(!lower().take_close_request(), "a request is not for the lower overlay");
        assert!(upper().take_close_request());

        let lower_before = lower().id;
        SHOW_UPPER.with(|slot| slot.get().unwrap().set(false));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(lower().id, lower_before, "the lower overlay is the same one: it was not shown again");
        // The upper overlay's own signal went with its component; what is
        // left to see is that its place on the stack went too.
        assert!(*lower().shown.peek(), "and the lower one is still there");
        assert!(lower().is_top(), "the upper dialog left the tree, so the lower one is the top");

        let last_showing = upper();
        SHOW_UPPER.with(|slot| slot.get().unwrap().set(true));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(*upper().shown.peek());
        assert_ne!(upper().id, last_showing.id, "shown again is a new showing");
        assert_eq!(upper().z_index(), 51);
        assert!(upper().take_close_request(), "and takes a request again");
        assert!(!lower().take_close_request());

        for id in [lower().id, upper().id] {
            leave(id);
        }
    }

    /// Put a fresh overlay on the stack: its id and its layer.
    fn enter_new(base: usize) -> (u64, usize) {
        let id = NEXT_ID.with(|next| {
            let id = next.get();
            next.set(id.wrapping_add(1));
            id
        });
        (id, enter(id, base, None, false))
    }

    #[test]
    fn non_dismissible_top_dialog_consumes_back_and_blocks_lower_overlay() {
        use std::cell::Cell;
        thread_local! {
            static LOWER_CLOSED: Cell<bool> = const { Cell::new(false) };
            static IDS: Cell<(Option<u64>, Option<u64>)> = const { Cell::new((None, None)) };
        }
        LOWER_CLOSED.with(|c| c.set(false));
        IDS.with(|c| c.set((None, None)));

        #[allow(non_snake_case)]
        fn App() -> Element {
            let lower = use_overlay(50);
            let upper = use_overlay(50);
            IDS.with(|c| c.set((Some(lower.id), Some(upper.id))));
            let on_lower_close = use_callback(|()| {
                LOWER_CLOSED.with(|c| c.set(true));
            });
            rsx! {
                crate::dialog::DialogRoot {
                    default_open: true,
                    OverlayShown { overlay: lower, on_close: Some(on_lower_close) }
                }
                crate::dialog::DialogRoot {
                    default_open: true,
                    // Non-dismissible Modal passes `on_close: None` inside DialogRoot.
                    OverlayShown { overlay: upper, on_close: None }
                }
            }
        }

        let mut vdom = VirtualDom::new(App);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);

        assert!(
            request_close_topmost(),
            "non-dismissible top dialog must consume dismissal instead of falling through"
        );
        assert!(
            !LOWER_CLOSED.with(|c| c.get()),
            "lower overlay must not be dismissed while a non-dismissible dialog sits above it"
        );

        let (lower_id, upper_id) = IDS.with(|c| c.get());
        if let Some(id) = upper_id {
            leave(id);
        }
        if let Some(id) = lower_id {
            leave(id);
        }
    }

    #[test]
    fn custom_non_dialog_overlay_still_falls_through_to_external_handler() {
        let (lower_id, _) = enter_new(50);
        let (upper_id, _) = enter_new(50);

        assert!(
            !request_close_topmost(),
            "non-dialog overlays without on_close leave dismissal to caller-managed handlers"
        );

        leave(upper_id);
        leave(lower_id);
    }

    #[test]
    fn toggling_dismissible_on_open_dialog_does_not_violate_hook_order() {
        use std::cell::Cell;
        thread_local! {
            static DISMISSIBLE: Cell<Option<Signal<bool>>> = const { Cell::new(None) };
            static LOWER_CLOSED: Cell<bool> = const { Cell::new(false) };
            static UPPER_CLOSED: Cell<bool> = const { Cell::new(false) };
            static IDS: Cell<(Option<u64>, Option<u64>)> = const { Cell::new((None, None)) };
        }
        DISMISSIBLE.with(|c| c.set(None));
        LOWER_CLOSED.with(|c| c.set(false));
        UPPER_CLOSED.with(|c| c.set(false));
        IDS.with(|c| c.set((None, None)));

        #[allow(non_snake_case)]
        fn App() -> Element {
            let lower = use_overlay(50);
            let upper = use_overlay(50);
            let dismissible = use_signal(|| true);
            DISMISSIBLE.with(|c| c.set(Some(dismissible)));
            IDS.with(|c| c.set((Some(lower.id), Some(upper.id))));
            let on_lower_close = use_callback(|()| {
                LOWER_CLOSED.with(|c| c.set(true));
            });
            let on_upper_close = use_callback(|()| {
                UPPER_CLOSED.with(|c| c.set(true));
            });
            let is_dismissible = *dismissible.read();
            rsx! {
                crate::dialog::DialogRoot {
                    default_open: true,
                    OverlayShown { overlay: lower, on_close: Some(on_lower_close) }
                }
                crate::dialog::DialogRoot {
                    default_open: true,
                    OverlayShown {
                        overlay: upper,
                        on_close: is_dismissible.then_some(on_upper_close),
                    }
                }
            }
        }

        let mut vdom = VirtualDom::new(App);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);

        // Flip `dismissible: true -> false` while open (e.g. clicking Publish in a Modal).
        DISMISSIBLE.with(|c| c.get().unwrap().set(false));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(
            request_close_topmost(),
            "non-dismissible top dialog must still consume back/dismissal"
        );
        assert!(!UPPER_CLOSED.with(|c| c.get()));
        assert!(!LOWER_CLOSED.with(|c| c.get()));

        // Flip `dismissible: false -> true` once async action finishes.
        DISMISSIBLE.with(|c| c.get().unwrap().set(true));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(request_close_topmost());
        assert!(UPPER_CLOSED.with(|c| c.get()));
        assert!(!LOWER_CLOSED.with(|c| c.get()));

        let (lower_id, upper_id) = IDS.with(|c| c.get());
        if let Some(id) = upper_id {
            leave(id);
        }
        if let Some(id) = lower_id {
            leave(id);
        }
    }

    #[test]
    fn explicit_blocks_dismissal_blocks_outside_dialog_without_on_close() {
        use std::cell::Cell;
        thread_local! {
            static BLOCKS: Cell<Option<Signal<Option<bool>>>> = const { Cell::new(None) };
            static LOWER_CLOSED: Cell<bool> = const { Cell::new(false) };
            static IDS: Cell<(Option<u64>, Option<u64>)> = const { Cell::new((None, None)) };
        }
        BLOCKS.with(|c| c.set(None));
        LOWER_CLOSED.with(|c| c.set(false));
        IDS.with(|c| c.set((None, None)));

        #[allow(non_snake_case)]
        fn App() -> Element {
            let lower = use_overlay(50);
            let upper = use_overlay(10_000);
            let blocks = use_signal(|| Some(true));
            BLOCKS.with(|c| c.set(Some(blocks)));
            IDS.with(|c| c.set((Some(lower.id), Some(upper.id))));
            let on_lower_close = use_callback(|()| {
                LOWER_CLOSED.with(|c| c.set(true));
            });
            rsx! {
                crate::dialog::DialogRoot {
                    default_open: true,
                    OverlayShown { overlay: lower, on_close: Some(on_lower_close) }
                }
                // Non-dialog overlay (e.g. PrivacyLockBackdrop) explicitly blocking dismissal.
                OverlayShown {
                    overlay: upper,
                    on_close: None,
                    blocks_dismissal: *blocks.read(),
                }
            }
        }

        let mut vdom = VirtualDom::new(App);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);

        assert!(
            request_close_topmost(),
            "explicit blocks_dismissal = Some(true) must consume back/dismissal even outside DialogRoot"
        );
        assert!(
            !LOWER_CLOSED.with(|c| c.get()),
            "lower overlay must never be closed behind a dismissal-blocking overlay"
        );

        // Switching blocks_dismissal to Some(false) releases dismissal fallthrough.
        BLOCKS.with(|c| c.get().unwrap().set(Some(false)));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(
            !request_close_topmost(),
            "blocks_dismissal = Some(false) without on_close falls through"
        );
        assert!(!LOWER_CLOSED.with(|c| c.get()));

        let (lower_id, upper_id) = IDS.with(|c| c.get());
        if let Some(id) = upper_id {
            leave(id);
        }
        if let Some(id) = lower_id {
            leave(id);
        }
    }
}
