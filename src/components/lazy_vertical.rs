//! Progressive Web WASM vertical chunk loader and loading/error boundary.
//!
//! - When compiled with `--features wasm_split` on `wasm32`, each vertical
//!   declares ONE coarse `wasm_splitter::lazy_loader!` entry point so all
//!   routes inside that vertical share a single deferred `.wasm` module with
//!   zero per-route duplication.
//! - On native builds (`desktop`, `mobile`, `playstore`) and non-split Web dev
//!   builds (`dx serve`, default `e2e`), `VerticalLoader` compiles to a direct
//!   zero-overhead synchronous function call with zero `__wasm_split.js` import.
//! - Wraps chunk loading with a semantic-token skeleton, a bounded fetch
//!   timeout (protecting against hung offline fetches where `__wasm_split.js`
//!   swallows errors), and a retry/back recovery surface.

use dioxus::prelude::*;

#[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
use crate::hooks::use_stale_guard;

/// Handle to a coarse vertical chunk entry point.
pub struct VerticalLoader<Args: 'static> {
    #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
    inner: &'static wasm_splitter::LazyLoader<Args, Element>,
    #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
    loaded: &'static std::sync::atomic::AtomicBool,
    #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
    entry: fn(Args) -> Element,
}

impl<Args: 'static> Clone for VerticalLoader<Args> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Args: 'static> Copy for VerticalLoader<Args> {}

impl<Args: 'static> PartialEq for VerticalLoader<Args> {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
        {
            std::ptr::eq(self.inner, other.inner)
        }
        #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
        {
            std::ptr::fn_addr_eq(self.entry, other.entry)
        }
    }
}

impl<Args: 'static> VerticalLoader<Args> {
    #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
    pub const fn from_wasm_split(
        inner: &'static wasm_splitter::LazyLoader<Args, Element>,
        loaded: &'static std::sync::atomic::AtomicBool,
    ) -> Self {
        Self { inner, loaded }
    }

    #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
    pub const fn from_direct(entry: fn(Args) -> Element) -> Self {
        Self { entry }
    }

    /// Returns `true` if this split chunk is already loaded in memory.
    #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
    pub fn is_loaded(&self) -> bool {
        self.loaded.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Trigger async download and instantiation of the split `.wasm` chunk.
    /// Returns `true` if the chunk is ready to invoke.
    pub async fn load(&self) -> bool {
        #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
        {
            if self.loaded.load(std::sync::atomic::Ordering::Acquire) {
                return true;
            }
            let ok = self.inner.load().await;
            if ok {
                self.loaded.store(true, std::sync::atomic::Ordering::Release);
            }
            ok
        }
        #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
        {
            true
        }
    }

    /// Invoke the split chunk synchronously if already loaded.
    /// Returns `None` if the split chunk has not finished loading yet.
    pub fn try_call(&self, args: Args) -> Option<Element> {
        #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
        {
            match self.inner.call(args) {
                Ok(el) => {
                    self.loaded.store(true, std::sync::atomic::Ordering::Release);
                    Some(el)
                }
                Err(_) => None,
            }
        }
        #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
        {
            Some((self.entry)(args))
        }
    }
}

/// Declare a coarse vertical chunk loader backed by `wasm_splitter::lazy_loader!`
/// on split Web WASM builds and a direct function pointer everywhere else.
#[macro_export]
macro_rules! define_vertical_loader {
    ($vis:vis static $name:ident : $args_ty:ty, module = $mod_name:literal, entry = $entry_fn:ident) => {
        #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
        $vis static $name: $crate::components::lazy_vertical::VerticalLoader<$args_ty> = {
            use wasm_splitter as wasm_split;
            static RAW_LOADER: wasm_split::LazyLoader<$args_ty, dioxus::prelude::Element> =
                wasm_split::lazy_loader!(extern $mod_name fn $entry_fn(args: $args_ty) -> dioxus::prelude::Element);
            static LOADED_FLAG: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            $crate::components::lazy_vertical::VerticalLoader::from_wasm_split(
                &RAW_LOADER,
                &LOADED_FLAG,
            )
        };

        #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
        $vis static $name: $crate::components::lazy_vertical::VerticalLoader<$args_ty> =
            $crate::components::lazy_vertical::VerticalLoader::from_direct($entry_fn);
    };
}

#[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
#[derive(Clone, PartialEq)]
enum LoadState {
    Loading,
    Loaded,
    Failed(String),
}

#[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
const CHUNK_LOAD_TIMEOUT_MS: u32 = 15_000;

/// Mounts a deferred vertical chunk with a semantic-token loading skeleton,
/// fetch timeout guard, and offline/retry fallback.
#[component]
pub fn LazyVerticalBoundary<Args: Clone + PartialEq + 'static>(
    loader: VerticalLoader<Args>,
    args: Args,
    label: String,
    #[props(default)] compact: bool,
) -> Element {
    // Fast path: on native, non-split web, or any already-loaded split chunk,
    // render immediately with zero extra signal/effect overhead or flicker.
    #[cfg(not(all(target_arch = "wasm32", feature = "wasm_split")))]
    {
        let _ = (&label, compact);
        loader.try_call(args).unwrap_or_else(|| rsx! {})
    }

    #[cfg(all(target_arch = "wasm32", feature = "wasm_split"))]
    {
        let mut load_state = use_signal(|| {
            if loader.is_loaded() {
                LoadState::Loaded
            } else {
                LoadState::Loading
            }
        });
        let stale = use_stale_guard();
        let nav = use_navigator();

        use_effect(move || {
            if matches!(*load_state.peek(), LoadState::Loaded) {
                return;
            }
            let stamp = stale.bump();
            spawn(async move {
                use futures::future::{select, Either};
                use std::pin::pin;

                let load_fut = pin!(loader.load());
                let timeout_fut = pin!(crate::platform::timer::sleep_ms(CHUNK_LOAD_TIMEOUT_MS));
                let outcome = match select(load_fut, timeout_fut).await {
                    Either::Left((true, _)) => LoadState::Loaded,
                    Either::Left((false, _)) => LoadState::Failed(
                        "Module could not be downloaded. Check your connection and retry."
                            .to_string(),
                    ),
                    Either::Right((_, _)) => LoadState::Failed(
                        "Timed out loading this section. Check your connection and retry."
                            .to_string(),
                    ),
                };
                if stale.is_stale(stamp) {
                    return;
                }
                load_state.set(outcome);
            });
        });

        // If already loaded (either previously cached or just settled), render directly.
        if let Some(el) = loader.try_call(args) {
            return el;
        }

        match &*load_state.read() {
            LoadState::Loaded => {
                // Should have been handled by `try_call` above; show fallback defensively.
                rsx! {
                    div { class: "p-6 text-center text-sm text-muted-foreground",
                        "Unable to initialize {label}."
                    }
                }
            }
            LoadState::Loading => {
                if compact {
                    rsx! {
                        div {
                            class: "flex items-center gap-2 px-3 py-2 text-xs text-muted-foreground",
                            role: "status",
                            span { class: "inline-block w-3.5 h-3.5 rounded-full border-2 border-primary/30 border-t-primary animate-spin" }
                            span { "Loading {label}…" }
                        }
                    }
                } else {
                    rsx! {
                        div {
                            class: "w-full max-w-3xl mx-auto px-4 py-8 space-y-4",
                            role: "status",
                            "aria-busy": "true",
                            div { class: "flex items-center gap-3",
                                div { class: "w-5 h-5 rounded-full border-2 border-primary/30 border-t-primary animate-spin shrink-0" }
                                span { class: "text-sm font-medium text-muted-foreground",
                                    "Loading {label}…"
                                }
                            }
                            div { class: "space-y-3 animate-pulse",
                                div { class: "h-28 rounded-xl bg-muted/60 border border-border/50" }
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                    div { class: "h-24 rounded-xl bg-muted/50 border border-border/40" }
                                    div { class: "h-24 rounded-xl bg-muted/50 border border-border/40" }
                                }
                                div { class: "h-36 rounded-xl bg-muted/40 border border-border/40" }
                            }
                        }
                    }
                }
            }
            LoadState::Failed(reason) => {
                let reason = reason.clone();
                rsx! {
                    div { class: "w-full max-w-md mx-auto my-10 p-6 rounded-xl bg-card border border-border text-center space-y-4",
                        div { class: "space-y-1.5",
                            h2 { class: "text-base font-semibold text-foreground",
                                "Couldn't load {label}"
                            }
                            p { class: "text-sm text-muted-foreground", "{reason}" }
                        }
                        div { class: "flex items-center justify-center gap-2.5",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-lg bg-primary text-primary-foreground text-sm font-medium hover:opacity-90 transition cursor-pointer",
                                onclick: move |_| {
                                    // `wasm-split`'s internal LazySplitLoader caches failed/hung
                                    // promises per page lifecycle; reload retries the fetch cleanly.
                                    if let Some(win) = web_sys::window() {
                                        let _ = win.location().reload();
                                    }
                                },
                                "Retry"
                            }
                            if !compact {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-lg bg-accent text-foreground text-sm font-medium hover:bg-accent/80 transition cursor-pointer",
                                    onclick: move |_| {
                                        if nav.can_go_back() {
                                            nav.go_back();
                                        } else {
                                            let _ = nav.replace(crate::routes::Route::Home { list: String::new() });
                                        }
                                    },
                                    "Go Back"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
