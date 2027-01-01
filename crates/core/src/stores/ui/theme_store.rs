use crate::platform::storage;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub enum Theme {
    Light,
    Dark,
    #[default]
    System,
}
impl Theme {
    pub fn as_str(&self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::System => "system",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::System,
        }
    }
}
/// Global theme state
pub static THEME: GlobalSignal<Theme> = Signal::global(Theme::default);
const STORAGE_KEY: &str = "nostr_theme";

#[cfg(feature = "native")]
static SYSTEM_THEME_IS_DARK: GlobalSignal<bool> = Signal::global(|| false);

/// Pure helper resolving whether dark mode should be active for a given theme
/// preference and detected OS dark-mode flag.
fn resolve_dark_mode(theme: Theme, system_is_dark: bool) -> bool {
    match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => system_is_dark,
    }
}

/// Initialize theme from storage and sync OS system dark-mode state.
///
/// Called once per `App` / `VirtualDom` mount (so Android Activity recreation
/// re-hydrates `SYSTEM_THEME_IS_DARK` and attaches a fresh listener bound to
/// the new `VirtualDom`, never bricked by a process-global `Once`).
pub fn init_theme() {
    if let Ok(theme_str) = storage::get::<String>(STORAGE_KEY) {
        let theme = Theme::from_str(&theme_str);
        *THEME.write() = theme;
        log::info!("Loaded theme from storage: {:?}", theme);
    } else {
        *THEME.write() = Theme::System;
        log::info!("Using system theme preference");
    }

    // On Android, read `Configuration.UI_MODE_NIGHT_MASK` synchronously BEFORE
    // applying the initial theme so cold boot and Activity recreation start in
    // the exact OS theme instead of defaulting to Light or relying on flaky
    // WebView `matchMedia("(prefers-color-scheme: dark)")`.
    #[cfg(feature = "mobile_platform")]
    {
        let system_dark = crate::platform::mobile::is_system_dark_mode();
        *SYSTEM_THEME_IS_DARK.write() = system_dark;
        log::info!("Android system dark mode detected: dark={}", system_dark);
    }

    #[cfg(feature = "native")]
    start_native_theme_listener();

    apply_theme();
}
/// Set theme UI state only (internal use, no Nostr sync)
pub fn set_theme_internal(theme: Theme) {
    let changed = *THEME.peek() != theme;
    if changed {
        *THEME.write() = theme;
        if let Err(e) = storage::set(STORAGE_KEY, &theme.as_str()) {
            log::warn!("Failed to persist theme to storage: {}", e);
        }
        log::info!("Theme changed to: {:?}", theme);
    }
    // Always re-apply to DOM / Android system bars even when unchanged so
    // post-mount hydration (`UserPrefsBlob::apply`) repairs any early WebView
    // eval race.
    apply_theme();
}
/// Set theme and persist to local storage and encrypted Nostr NIP-78 prefs
/// across all platforms (Web, Linux Desktop, and Android).
pub fn set_theme(theme: Theme) {
    set_theme_internal(theme);
    use crate::stores::settings_store;
    if dioxus::core::Runtime::try_current().is_some() {
        dioxus::core::spawn_forever(async move {
            settings_store::update_theme(theme).await;
        });
    }
}
/// Apply theme to document (and Android system bars / WebView)
pub fn apply_theme() {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use web_sys::window;
        if let Some(win) = window()
            && let Some(document) = win.document()
            && let Some(root) = document.document_element()
        {
            let _ = root
                .class_list()
                .toggle_with_force("dark", is_dark_mode_peek());
        }
    }
    #[cfg(feature = "native")]
    {
        #[cfg(feature = "mobile_platform")]
        {
            let is_dark = is_dark_mode_peek();
            if let Err(e) = crate::platform::mobile::set_system_bars_theme(is_dark) {
                log::debug!("Android system bars theme sync deferred: {}", e);
            }
        }
        if let Some(rt) = dioxus::core::Runtime::try_current()
            && rt
                .consume_context_from_scope::<std::rc::Rc<dyn dioxus::document::Document>>(
                    dioxus::core::ScopeId::ROOT,
                )
                .is_some()
        {
            dioxus::core::spawn_forever(async move {
                // Re-read the latest theme right before evaluating JS so rapid
                // back-to-back startup calls (`init_theme` + `UserPrefsBlob::apply`)
                // can never apply an older theme out of order.
                let latest_dark = is_dark_mode_peek();
                let color_scheme = if latest_dark { "dark" } else { "light" };
                let js = format!(
                    "document.documentElement.classList.toggle('dark', {}); document.documentElement.style.colorScheme = {};",
                    if latest_dark { "true" } else { "false" },
                    crate::platform::editor_dom::js_string_literal(color_scheme)
                );
                if let Err(e) = dioxus::prelude::document::eval(&js).await {
                    log::warn!("Failed to apply theme on native: {:?}", e);
                }
            });
        }
    }
}

/// Non-reactive dark-mode check safe for async tasks and event handlers.
#[cfg(any(
    all(feature = "web", target_arch = "wasm32"),
    feature = "native",
    test
))]
fn is_dark_mode_peek() -> bool {
    let theme = *THEME.peek();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    let system_dark = {
        use web_sys::window;
        window()
            .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
            .is_some_and(|m| m.matches())
    };
    #[cfg(feature = "native")]
    let system_dark = *SYSTEM_THEME_IS_DARK.peek();
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "native")))]
    let system_dark = false;
    resolve_dark_mode(theme, system_dark)
}

/// Check if dark mode is active (reactive when called during render).
pub fn is_dark_mode() -> bool {
    let theme = *THEME.read();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    let system_dark = {
        use web_sys::window;
        window()
            .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
            .is_some_and(|m| m.matches())
    };
    #[cfg(feature = "native")]
    let system_dark = *SYSTEM_THEME_IS_DARK.read();
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "native")))]
    let system_dark = false;
    resolve_dark_mode(theme, system_dark)
}

#[cfg(feature = "mobile_platform")]
fn start_native_theme_listener() {
    let mut last_seen = crate::platform::mobile::android_system_theme_seq();
    dioxus::prelude::spawn(async move {
        loop {
            let (next_seq, is_dark) =
                crate::platform::mobile::wait_for_android_system_theme_change(last_seen).await;
            last_seen = next_seq;
            let previous = *SYSTEM_THEME_IS_DARK.peek();
            if previous != is_dark {
                log::info!("Android system theme changed: dark={}", is_dark);
                *SYSTEM_THEME_IS_DARK.write() = is_dark;
            }
            apply_theme();
        }
    });
}

#[cfg(all(feature = "native", not(feature = "mobile_platform")))]
fn start_native_theme_listener() {
    dioxus::prelude::spawn(async move {
        let mut eval = dioxus::prelude::document::eval(
            r#"
            const query = "(prefers-color-scheme: dark)";
            const media = typeof window.matchMedia === "function"
                ? window.matchMedia(query)
                : null;

            dioxus.send(Boolean(media && media.matches));

            if (media) {
                const sendUpdate = (event) => dioxus.send(Boolean(event.matches));
                if (typeof media.addEventListener === "function") {
                    media.addEventListener("change", sendUpdate);
                } else if (typeof media.addListener === "function") {
                    media.addListener(sendUpdate);
                }
            }

            await new Promise(() => {});
            "#,
        );

        loop {
            match eval.recv::<bool>().await {
                Ok(is_dark) => {
                    let previous = *SYSTEM_THEME_IS_DARK.peek();
                    if previous != is_dark {
                        log::info!("Native system theme changed: dark={}", is_dark);
                        *SYSTEM_THEME_IS_DARK.write() = is_dark;
                    }
                    apply_theme();
                }
                Err(e) => {
                    log::warn!("Native theme listener stopped: {:?}", e);
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_round_trips_wire_strings() {
        assert_eq!(Theme::from_str("light"), Theme::Light);
        assert_eq!(Theme::from_str("dark"), Theme::Dark);
        assert_eq!(Theme::from_str("system"), Theme::System);
        assert_eq!(Theme::from_str("unknown"), Theme::System);
        assert_eq!(Theme::Light.as_str(), "light");
        assert_eq!(Theme::Dark.as_str(), "dark");
        assert_eq!(Theme::System.as_str(), "system");
    }

    #[test]
    fn resolve_dark_mode_respects_explicit_and_system_preferences() {
        assert!(!resolve_dark_mode(Theme::Light, true));
        assert!(!resolve_dark_mode(Theme::Light, false));
        assert!(resolve_dark_mode(Theme::Dark, true));
        assert!(resolve_dark_mode(Theme::Dark, false));
        assert!(resolve_dark_mode(Theme::System, true));
        assert!(!resolve_dark_mode(Theme::System, false));
    }

    #[test]
    fn apply_theme_and_dark_mode_peek_do_not_panic_on_host_targets() {
        fn app() -> Element {
            apply_theme();
            let _ = is_dark_mode_peek();
            rsx! {}
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
    }
}
