//! Timed serializer with debouncing for LocalStorage operations
//!
//! Reduces frequent write operations by batching updates within a time window.
//! Designed to minimize storage I/O.
//!
//! # Benefits
//! - Reduces LocalStorage writes from dozens per second to one per interval
//! - Prevents UI jank from synchronous storage operations
//! - Saves battery on mobile devices
//! - Reduces wear on storage (especially important for embedded devices)
//!
//! # Example
//! ```
//! // Instead of saving on every bookmark toggle:
//! bookmarks.save_immediately(); // Called 10x per second = 10 writes
//!
//! // Use debounced saving:
//! bookmarks.request_save(); // Called 10x per second = 1 write after 1s delay
//! ```
#[cfg(feature = "web")]
use gloo_timers::callback::Timeout;
use std::cell::RefCell;
use std::rc::Rc;

/// A debouncer that delays execution until a quiet period
#[allow(dead_code)]
pub struct Debouncer {
    #[cfg(feature = "web")]
    timeout: Rc<RefCell<Option<Timeout>>>,
    #[cfg(feature = "native")]
    generation: Rc<std::cell::Cell<u32>>,
    delay_ms: u32,
}
#[allow(dead_code)]
impl Debouncer {
    /// Create a new debouncer with specified delay in milliseconds
    pub fn new(delay_ms: u32) -> Self {
        Self {
            #[cfg(feature = "web")]
            timeout: Rc::new(RefCell::new(None)),
            #[cfg(feature = "native")]
            generation: Rc::new(std::cell::Cell::new(0)),
            delay_ms,
        }
    }
    /// Schedule a callback to run after the delay period
    /// If called again before the delay expires, the previous call is cancelled
    #[cfg(feature = "web")]
    pub fn debounce<F>(&self, callback: F)
    where
        F: FnOnce() + 'static,
    {
        *self.timeout.borrow_mut() = None;
        #[allow(
            clippy::disallowed_methods,
            reason = "a callback-style timer with no platform wrapper yet; a future timer would need a Dioxus runtime (see the native arm)"
        )]
        let timeout = Timeout::new(self.delay_ms, callback);
        *self.timeout.borrow_mut() = Some(timeout);
    }

    /// Schedule a callback to run after the delay period (native: Dioxus spawn + sleep).
    /// Requires an active Dioxus runtime; calling this outside a UI/runtime context can panic.
    /// If called again before the delay expires, the previous call is cancelled.
    #[cfg(feature = "native")]
    pub fn debounce<F>(&self, callback: F)
    where
        F: FnOnce() + 'static,
    {
        let gen = self.generation.get().wrapping_add(1);
        self.generation.set(gen);
        let generation = Rc::clone(&self.generation);
        let delay_ms = self.delay_ms;
        dioxus::prelude::spawn(async move {
            crate::platform::timer::sleep_ms(delay_ms).await;
            if generation.get() == gen {
                callback();
            }
        });
    }

    /// Cancel any pending debounced call
    #[cfg(feature = "web")]
    pub fn cancel(&self) {
        self.invalidate();
    }
    /// Cancel any pending debounced call
    #[cfg(feature = "native")]
    pub fn cancel(&self) {
        self.invalidate();
    }
    /// Invalidate any pending debounced call without executing it.
    #[cfg(feature = "web")]
    pub fn invalidate(&self) {
        *self.timeout.borrow_mut() = None;
    }
    /// Invalidate any pending debounced call without executing it.
    #[cfg(feature = "native")]
    pub fn invalidate(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}
impl Clone for Debouncer {
    fn clone(&self) -> Self {
        Self {
            #[cfg(feature = "web")]
            timeout: Rc::clone(&self.timeout),
            #[cfg(feature = "native")]
            generation: Rc::clone(&self.generation),
            delay_ms: self.delay_ms,
        }
    }
}
/// Timed serializer that debounces save operations.
///
/// `Clone` shares `pending_data` and the underlying `debouncer`, so cloned values
/// coordinate pending saves and cancellation. Use [`TimedSerializer::fork`] when
/// you need an independent pending buffer and timer.
#[allow(dead_code)]
pub struct TimedSerializer<T: Clone + 'static> {
    debouncer: Debouncer,
    pending_data: Rc<RefCell<Option<T>>>,
}
#[allow(dead_code)]
impl<T: Clone + 'static> TimedSerializer<T> {
    /// Create a new timed serializer with default 1 second delay
    pub fn new() -> Self {
        Self::with_delay(1000)
    }
    /// Create a new timed serializer with custom delay in milliseconds
    pub fn with_delay(delay_ms: u32) -> Self {
        Self {
            debouncer: Debouncer::new(delay_ms),
            pending_data: Rc::new(RefCell::new(None)),
        }
    }
    /// Request to save data (will be debounced)
    ///
    /// Multiple calls within the delay window will be batched into one save
    pub fn save<F>(&self, data: T, save_fn: F)
    where
        F: FnOnce(T) + 'static,
    {
        *self.pending_data.borrow_mut() = Some(data);
        let pending_data = Rc::clone(&self.pending_data);
        self.debouncer.debounce(move || {
            if let Some(data) = pending_data.borrow_mut().take() {
                save_fn(data);
            }
        });
    }
    /// Create a serializer with the same debounce delay but independent state.
    pub fn fork(&self) -> Self {
        Self {
            debouncer: Debouncer::new(self.debouncer.delay_ms),
            pending_data: Rc::new(RefCell::new(None)),
        }
    }
    /// Immediately flush any pending save
    pub fn flush<F>(&self, save_fn: F)
    where
        F: FnOnce(T),
    {
        self.debouncer.invalidate();
        if let Some(data) = self.pending_data.borrow_mut().take() {
            save_fn(data);
        }
    }
    /// Cancel any pending save
    pub fn cancel(&self) {
        self.debouncer.cancel();
        *self.pending_data.borrow_mut() = None;
    }
}
impl<T: Clone + 'static> Default for TimedSerializer<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Clone + 'static> Clone for TimedSerializer<T> {
    /// Clone with shared pending data and shared debounce state.
    fn clone(&self) -> Self {
        Self {
            debouncer: self.debouncer.clone(),
            pending_data: Rc::clone(&self.pending_data),
        }
    }
}
/// Helper function to create a debounced callback
///
/// # Example
/// ```
/// let debounced_save = create_debounced(1000, || {
///     save_to_storage();
/// });
///
/// // Call multiple times rapidly
/// debounced_save(); // Scheduled
/// debounced_save(); // Previous cancelled, new scheduled
/// debounced_save(); // Previous cancelled, new scheduled
/// // Only one save happens after 1 second
/// ```
#[allow(dead_code)]
pub fn create_debounced<F>(delay_ms: u32, callback: F) -> impl Fn()
where
    F: Fn() + 'static,
{
    let debouncer = Debouncer::new(delay_ms);
    let callback = Rc::new(callback);
    move || {
        let callback = Rc::clone(&callback);
        debouncer.debounce(move || callback());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_debouncer_creation() {
        let debouncer = Debouncer::new(1000);
        assert_eq!(debouncer.delay_ms, 1000);
    }
    #[test]
    fn test_timed_serializer_creation() {
        let serializer = TimedSerializer::<String>::new();
        assert!(serializer.pending_data.borrow().is_none());
    }
    #[test]
    fn test_timed_serializer_with_custom_delay() {
        let serializer = TimedSerializer::<String>::with_delay(500);
        assert_eq!(serializer.debouncer.delay_ms, 500);
    }
    #[cfg(feature = "web")]
    #[ignore = "requires wasm test runtime"]
    #[test]
    fn test_pending_data_storage() {
        use std::sync::{Arc, Mutex};
        let serializer = TimedSerializer::<String>::new();
        let called = Arc::new(Mutex::new(false));
        let called_clone = Arc::clone(&called);
        serializer.save("test".to_string(), move |_data| {
            *called_clone.lock().unwrap() = true;
        });
        assert!(serializer.pending_data.borrow().is_some());
    }
    #[cfg(feature = "web")]
    #[ignore = "requires wasm test runtime"]
    #[test]
    fn test_cancel() {
        let serializer = TimedSerializer::<String>::new();
        serializer.save("test".to_string(), |_| {});
        serializer.cancel();
        assert!(serializer.pending_data.borrow().is_none());
    }
    #[cfg(feature = "native")]
    #[test]
    fn test_native_cancel_uses_generation() {
        let debouncer = Debouncer::new(100);
        let initial_gen = debouncer.generation.get();
        debouncer.cancel();
        let after_cancel_gen = debouncer.generation.get();
        assert_ne!(initial_gen, after_cancel_gen);
    }
    #[cfg(feature = "native")]
    #[test]
    fn test_native_invalidate_uses_generation() {
        let debouncer = Debouncer::new(100);
        let initial_gen = debouncer.generation.get();
        debouncer.invalidate();
        let after_invalidate_gen = debouncer.generation.get();
        assert_ne!(initial_gen, after_invalidate_gen);
    }
}
