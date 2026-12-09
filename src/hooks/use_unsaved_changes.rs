//! Unsaved Changes Detection Hook
//!
//! Provides dirty state tracking and browser navigation warnings
//! for forms with important content (articles, drafts, etc.)
//!
//! The `beforeunload` handler is gated on the target, not on the `web`
//! feature: a native host built with that feature (`cargo test`) has no
//! window to register it on.
use dioxus::prelude::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsCast;
/// Result of the unsaved changes hook
///
/// This struct is Copy since Signal<T> is Copy, allowing it to be
/// used in multiple closures without ownership issues.
#[derive(Clone, Copy)]
pub struct UseUnsavedChanges {
    /// Whether content has changed since last save
    pub is_dirty: Signal<bool>,
    /// Hash of the last saved state (None if never saved)
    pub last_saved_hash: Signal<Option<u64>>,
}
impl UseUnsavedChanges {
    /// `current_hash` is saved: from here on, only a change away from it is
    /// an unsaved one. Called when a form's own save succeeds, and when an
    /// edit form has filled its fields with what is stored.
    pub fn mark_saved(mut self, current_hash: u64) {
        self.last_saved_hash.set(Some(current_hash));
        self.is_dirty.set(false);
    }
    /// Forget the saved state: the content as it is next seen becomes the
    /// baseline. Called when a form is emptied for a new entry.
    pub fn reset(mut self) {
        self.last_saved_hash.set(None);
        self.is_dirty.set(false);
    }
}
/// Hook for tracking unsaved changes in forms
///
/// Tracks whether content has changed and registers a `beforeunload`
/// handler to warn users before leaving with unsaved changes.
///
/// The first content the hook sees is the saved state. A form that fills
/// its fields after mounting (an edit form, loading what is stored) calls
/// [`UseUnsavedChanges::mark_saved`] once they are filled, or the loaded
/// content reads as an edit.
///
/// # Arguments
/// * `content_hash` - A memoized signal containing the hash of current content
///
/// # Returns
/// `UseUnsavedChanges` struct with signals for dirty state and last saved hash
///
/// # Example
/// ```rust,ignore
/// let title = use_signal(|| String::new());
/// let content = use_signal(|| String::new());
///
/// let content_hash = use_memo(move || {
///     calculate_hash(&title.read(), &content.read())
/// });
///
/// let unsaved = use_unsaved_changes(content_hash);
///
/// // Check if dirty
/// if *unsaved.is_dirty.read() {
///     // Show save reminder
/// }
///
/// // After successful save
/// unsaved.mark_saved(*content_hash.read());
/// ```
pub fn use_unsaved_changes(content_hash: Memo<u64>) -> UseUnsavedChanges {
    let mut is_dirty = use_signal(|| false);
    let mut last_saved_hash = use_signal(|| None::<u64>);
    use_effect(move || {
        // `content_hash` is the effect's one real dependency (tracked read).
        // `last_saved_hash` is read UNTRACKED: the effect writes it on the
        // first run, and a tracked read would subscribe the effect to the
        // signal it writes — a redundant re-run on every baseline change.
        let current = *content_hash.read();
        let previous = *last_saved_hash.peek();
        let (saved_hash, dirty) = dirty_transition(current, previous);
        if previous != saved_hash {
            last_saved_hash.set(saved_hash);
        }
        is_dirty.set(dirty);
    });
    #[cfg(target_arch = "wasm32")]
    {
        let mut closure_id = use_signal(|| 0u32);
        use_effect(move || {
            // Defensive: unregister the previous handler before registering a
            // new one. Currently a no-op on first run (prev == 0), but if a
            // future edit makes this effect reactive, this prevents the prior
            // Closure from being dropped while JS still holds its function ref.
            // `closure_id` is read UNTRACKED (`peek`): this effect writes the
            // signal on the next line, so a tracked read would subscribe the
            // effect to its own output and re-register the handler forever.
            let prev = *closure_id.peek();
            if prev != 0 {
                unregister_beforeunload_id(prev);
            }
            closure_id.set(register_beforeunload(is_dirty));
        });
        use_drop(move || {
            if *closure_id.read() != 0 {
                unregister_beforeunload_id(*closure_id.read());
            }
        });
    }
    UseUnsavedChanges {
        is_dirty,
        last_saved_hash,
    }
}

/// Result of [`dirty_transition`]: the saved baseline to store (always
/// `Some` — the first observed hash becomes the baseline) and the dirty flag.
type DirtyState = (Option<u64>, bool);

/// Pure dirty-state transition for [`use_unsaved_changes`].
///
/// The first hash ever observed becomes the saved baseline (clean). From then
/// on the baseline is kept as-is and the content is dirty exactly when its
/// hash differs from the baseline.
fn dirty_transition(current_hash: u64, saved_hash: Option<u64>) -> DirtyState {
    match saved_hash {
        Some(saved) => (Some(saved), current_hash != saved),
        None => (Some(current_hash), false),
    }
}
/// Calculate hash for arbitrary content
/// Kept for future single-field hash calculations
#[allow(dead_code)]
pub fn calculate_hash<T: Hash>(content: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}
/// Calculate hash for multiple string fields
pub fn calculate_multi_hash(fields: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for field in fields {
        field.hash(&mut hasher);
    }
    hasher.finish()
}
#[cfg(target_arch = "wasm32")]
thread_local! {
    #[allow(clippy::type_complexity)]
    static BEFOREUNLOAD_CLOSURES: std::cell::RefCell<
        Vec<(u32, Closure<dyn FnMut(web_sys::BeforeUnloadEvent)>)>,
    > = const { std::cell::RefCell::new(Vec::new()) };
    static NEXT_CLOSURE_ID: std::cell::RefCell<u32> = const { std::cell::RefCell::new(1) };
}
#[cfg(target_arch = "wasm32")]
fn register_beforeunload(is_dirty: Signal<bool>) -> u32 {
    use web_sys::BeforeUnloadEvent;
    let window = match web_sys::window() {
        Some(w) => w,
        None => return 0,
    };
    let closure = Closure::wrap(Box::new(move |event: BeforeUnloadEvent| {
        if *is_dirty.read() {
            event.set_return_value("You have unsaved changes. Are you sure you want to leave?");
            event.prevent_default();
        }
    }) as Box<dyn FnMut(BeforeUnloadEvent)>);
    let closure_id = NEXT_CLOSURE_ID.with(|cell| {
        let id = *cell.borrow();
        let mut cell_mut = cell.borrow_mut();
        let mut next = id.wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        *cell_mut = next;
        id
    });
    if let Err(e) =
        window.add_event_listener_with_callback("beforeunload", closure.as_ref().unchecked_ref())
    {
        log::warn!("Failed to add beforeunload listener: {:?}", e);
        return 0;
    }
    BEFOREUNLOAD_CLOSURES.with(|cell| {
        cell.borrow_mut().push((closure_id, closure));
    });
    closure_id
}
/// Unregister a specific beforeunload handler by its ID
#[allow(dead_code)]
#[cfg(target_arch = "wasm32")]
pub fn unregister_beforeunload_id(closure_id: u32) {
    let window = match web_sys::window() {
        Some(w) => w,
        None => return,
    };
    BEFOREUNLOAD_CLOSURES.with(|cell| {
        let mut vec = cell.borrow_mut();
        if let Some(pos) = vec.iter().position(|(id, _)| *id == closure_id) {
            let (_, closure) = vec.remove(pos);
            let _ = window.remove_event_listener_with_callback(
                "beforeunload",
                closure.as_ref().unchecked_ref(),
            );
        }
    });
}
/// Unregister the beforeunload handler (call on component unmount if needed)
/// Kept for backward compatibility - unregisters all handlers
#[allow(dead_code)]
#[cfg(target_arch = "wasm32")]
pub fn unregister_beforeunload() {
    let window = match web_sys::window() {
        Some(w) => w,
        None => return,
    };
    BEFOREUNLOAD_CLOSURES.with(|cell| {
        let mut vec = cell.borrow_mut();
        for (_id, closure) in vec.drain(..) {
            let _ = window.remove_event_listener_with_callback(
                "beforeunload",
                closure.as_ref().unchecked_ref(),
            );
        }
    });
}
#[allow(dead_code)]
#[cfg(not(target_arch = "wasm32"))]
pub fn unregister_beforeunload() {}
/// State for showing a leave confirmation dialog
/// Kept for future in-app navigation warning implementation
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct LeaveConfirmation {
    /// Whether to show the confirmation dialog
    pub show: bool,
    /// The intended navigation destination (for programmatic navigation)
    pub destination: Option<String>,
}
/// Hook for managing leave confirmation dialogs
///
/// Use this alongside `use_unsaved_changes` for in-app navigation warnings.
/// The browser's beforeunload handles browser close/refresh, while this
/// handles in-app route changes.
/// Kept for future in-app navigation warning implementation
#[allow(dead_code)]
pub fn use_leave_confirmation() -> Signal<LeaveConfirmation> {
    use_signal(LeaveConfirmation::default)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_calculate_hash() {
        let hash1 = calculate_hash(&"test");
        let hash2 = calculate_hash(&"test");
        let hash3 = calculate_hash(&"different");
        assert_eq!(hash1, hash2);
        assert_ne!(hash1, hash3);
    }
    #[test]
    fn test_calculate_multi_hash() {
        let hash1 = calculate_multi_hash(&["a", "b", "c"]);
        let hash2 = calculate_multi_hash(&["a", "b", "c"]);
        let hash3 = calculate_multi_hash(&["a", "b", "d"]);
        assert_eq!(hash1, hash2);
        assert_ne!(hash1, hash3);
    }

    /// First observed hash becomes the baseline and the form is clean.
    #[test]
    fn test_dirty_transition_first_run_adopts_baseline() {
        assert_eq!(dirty_transition(42, None), (Some(42), false));
    }

    /// Once a baseline exists it never moves (only an explicit save does),
    /// and the dirty flag tracks equality with it.
    #[test]
    fn test_dirty_transition_keeps_baseline_and_tracks_changes() {
        assert_eq!(dirty_transition(42, Some(42)), (Some(42), false));
        assert_eq!(dirty_transition(43, Some(42)), (Some(42), true));
        // Editing back to the saved content is clean again.
        assert_eq!(dirty_transition(42, Some(42)), (Some(42), false));
    }

    thread_local! {
        static TITLE: std::cell::Cell<Option<Signal<String>>> = const { std::cell::Cell::new(None) };
        static UNSAVED: std::cell::Cell<Option<UseUnsavedChanges>> = const { std::cell::Cell::new(None) };
        static HASH: std::cell::Cell<Option<Memo<u64>>> = const { std::cell::Cell::new(None) };
    }

    /// A form with one field, as the edit forms use the hook.
    fn EditForm() -> Element {
        let title = use_signal(String::new);
        let content_hash = use_memo(move || calculate_multi_hash(&[&title.read()]));
        let unsaved = use_unsaved_changes(content_hash);
        TITLE.with(|slot| slot.set(Some(title)));
        UNSAVED.with(|slot| slot.set(Some(unsaved)));
        HASH.with(|slot| slot.set(Some(content_hash)));
        rsx! {
            div { "{title}" }
        }
    }

    fn is_dirty() -> bool {
        UNSAVED.with(|slot| slot.get().unwrap().is_dirty).with(|dirty| *dirty)
    }

    fn current_hash() -> u64 {
        HASH.with(|slot| slot.get().unwrap()).with(|hash| *hash)
    }

    /// An edit form mounts empty and fills its fields with what is stored.
    /// Filling them is not an edit — the form says so with `mark_saved` —
    /// and a change after that is.
    #[test]
    fn a_form_filled_after_mounting_is_clean_once_marked_saved() {
        let mut vdom = VirtualDom::new(EditForm);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(!is_dirty(), "an empty form has nothing unsaved");

        // What is stored arrives. To the form alone that is a change like
        // any other...
        TITLE.with(|slot| slot.get().unwrap().set("Loaded".to_string()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(is_dirty(), "filled fields differ from the empty form the hook first saw");

        // ...so the form marks them saved as it fills them in.
        UNSAVED.with(|slot| slot.get().unwrap().mark_saved(current_hash()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(!is_dirty(), "what was loaded is the saved state");

        TITLE.with(|slot| slot.get().unwrap().set("Edited".to_string()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(is_dirty(), "a change after the load is an unsaved one");

        // Saved...
        UNSAVED.with(|slot| slot.get().unwrap().mark_saved(current_hash()));
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(!is_dirty(), "saved is clean");

        // ...and emptied for the next entry.
        TITLE.with(|slot| slot.get().unwrap().set(String::new()));
        UNSAVED.with(|slot| slot.get().unwrap().reset());
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(!is_dirty(), "an emptied form is a new baseline, not an edit of the saved one");
    }
}
