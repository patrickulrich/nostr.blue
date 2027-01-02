#![allow(non_snake_case)]
use dioxus::prelude::*;
use stores::{
    auth_store, nostr_client, nwc_store, reactions_store, relay,
    settings_store, sidebar_store, theme_store,
};

mod components;
pub use nostrblue_core::error;
mod feeds;
mod hooks;
mod lifecycle_wiring;
pub use nostrblue_platform as platform;
mod routes;
mod services;
mod stores;
mod utils;
use components::toast::ToastProvider;
pub use error::{NostrBlueError, Result};
fn main() {
    lifecycle_wiring::register_all();
    #[cfg(feature = "web")]
    {
        install_web_panic_hook();
        crate::platform::logging::init();
        crate::stores::relay::e2e_override::init_from_location();
        // Capture raw cold-boot pathname + query string BEFORE `Router::<Route>`
        // mounts so `?invite=<code>` on `/:address` and percent-encoded `%26`/`%3D`
        // query parameters survive `dioxus-router` 0.7's query parsing.
        if let Some(loc) = web_sys::window().map(|w| w.location()) {
            let pathname = loc.pathname().unwrap_or_default();
            let search = loc.search().unwrap_or_default();
            nostrblue_core::stores::ui::capture_initial_location_query(&pathname, &search);
        }
    }
    #[cfg(feature = "native")]
    {
        // Install the ring CryptoProvider before any TLS client config is
        // built (relay fast-connect, WebTransport). Prevents the rustls
        // panic when multiple provider features get unified onto rustls
        // (issue #381). Idempotent and race-safe: errors are ignored if a
        // provider was already installed.
        // rustls 0.23.49 deprecated `ring::default_provider` in favor of
        // post-quantum aws-lc-rs, which violates our ring-only TLS policy (#381).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let _ = env_logger::Builder::from_default_env()
            .filter_level(log::LevelFilter::Info)
            .try_init();
    }
    log::info!("Starting nostr.blue Rust client");
    #[cfg(feature = "desktop")]
    {
        if std::env::args().any(|arg| arg == "--keyring-self-test") {
            match crate::platform::secure_storage::desktop_keyring_self_test() {
                Ok(msg) => {
                    println!("{msg}");
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("Keyring self-test failed: {err}");
                    std::process::exit(1);
                }
            }
        }
        // Single-instance `nostr://` URI handoff via `$XDG_RUNTIME_DIR/nostrblue.sock`.
        if let Some(uri) = crate::platform::desktop_linux::extract_nostr_uri_from_args() {
            if crate::platform::desktop_linux::try_forward_nostr_uri_to_running_instance(&uri) {
                std::process::exit(0);
            }
            crate::platform::desktop_commands::send_desktop_command(
                crate::platform::desktop_commands::DesktopCommand::OpenNostrUri(uri),
            );
        }
        crate::platform::desktop_linux::start_single_instance_listener();

        // Synchronously hydrate device-local Tor/SOCKS5/HTTP proxy BEFORE
        // `LaunchBuilder::new()...launch(App)` creates the WebView or any early
        // network client (closes cold-boot clearnet IP/DNS leaks).
        settings_store::init_device_proxy_from_storage();

        let mut window_builder = dioxus::desktop::WindowBuilder::new().with_title("nostr.blue");
        if let Some(geom) = crate::platform::desktop_linux::load_window_geometry() {
            window_builder = window_builder
                .with_inner_size(dioxus::desktop::LogicalSize::new(geom.width, geom.height))
                .with_maximized(geom.maximized);
            if let (Some(x), Some(y)) = (geom.x, geom.y) {
                window_builder =
                    window_builder.with_position(dioxus::desktop::tao::dpi::PhysicalPosition::new(x, y));
            }
        }

        let cfg = dioxus::desktop::Config::default()
            .with_window(window_builder)
            .with_navigation_handler(|url| {
                // Dioxus's built-in handler already intercepts `dioxus://`, `http://`,
                // `https://`, and `mailto:` before invoking this fallback. Restrict
                // remaining custom-scheme navigations (iframes) strictly to active
                // nsite hosts and benign internal iframe schemes (`about:blank`, `blob:`).
                if url == "about:blank" || url.starts_with("blob:") {
                    return true;
                }
                if let Some(rest) = url.strip_prefix("nsite://") {
                    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
                    return host.starts_with("s-")
                        && host.len() == 34
                        && host[2..].bytes().all(|b| b.is_ascii_hexdigit())
                        && stores::nsite::manifests::get_active_manifest_for_site_key(host)
                            .is_some();
                }
                false
            })
            .with_asynchronous_custom_protocol(
                "nsite",
                services::nsite::protocol_handler::handle_nsite_protocol_request,
            );
        dioxus::LaunchBuilder::new().with_cfg(cfg).launch(App);
    }
    #[cfg(feature = "mobile_platform")]
    {
        // Synchronously hydrate device-local Tor/SOCKS5/HTTP proxy BEFORE
        // `LaunchBuilder::new()...launch(App)` creates `RustWebView`.
        // `tao::android_binding!` initializes `ndk_context` before `main()`, so
        // `set_http_proxy` applies OkHttp + Chromium `ProxyController` overrides
        // (waiting up to 2s on the main Looper) before any WebView network load.
        settings_store::init_device_proxy_from_storage();

        let cfg = dioxus::mobile::Config::default()
            // Never call `std::process::exit(0)` when the Android Activity window
            // closes: active foreground services (MediaPlaybackService,
            // NestForegroundService, NotificationRelayService) share this process
            // and must survive Activity teardown / recreation.
            .with_exits_when_last_window_closes(false)
            .with_navigation_handler(|url| {
                // Dioxus intercepts `dioxus://`, `http://`, `https://`, and `mailto:` first.
                // By default wry/dioxus-desktop allows all remaining schemes unless blocked here;
                // restrict custom schemes strictly to benign internal iframe schemes and active
                // nsite origins (preventing unauthorized scheme navigation in Play Store & nsite).
                if url == "about:blank" || url.starts_with("blob:") {
                    return true;
                }
                if let Some(rest) = url.strip_prefix("nsite://") {
                    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
                    let candidate = host.strip_suffix(".localhost").unwrap_or(host);
                    if candidate.starts_with("s-")
                        && candidate.len() == 34
                        && candidate[2..].bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return stores::nsite::manifests::get_active_manifest_for_site_key(
                            candidate,
                        )
                        .is_some();
                    }
                    if host.eq_ignore_ascii_case("localhost") {
                        let path_after_host =
                            rest.strip_prefix(host).unwrap_or("").trim_start_matches('/');
                        let first = path_after_host.split(['/', '?', '#']).next().unwrap_or("");
                        return first.starts_with("s-")
                            && first.len() == 34
                            && first[2..].bytes().all(|b| b.is_ascii_hexdigit())
                            && stores::nsite::manifests::get_active_manifest_for_site_key(first)
                                .is_some();
                    }
                }
                false
            })
            .with_asynchronous_custom_protocol(
                "nsite",
                services::nsite::protocol_handler::handle_nsite_protocol_request,
            );
        dioxus::LaunchBuilder::new().with_cfg(cfg).launch(App);
    }
    #[cfg(not(any(feature = "desktop", feature = "mobile_platform")))]
    {
        dioxus::launch(App);
    }
}

/// WASM time provider for nostr/nostr-sdk 0.45 (universal-time crate).
///
/// On `wasm32-unknown-unknown` every `Instant::now()`, `Instant::elapsed()`
/// and `Timestamp::now()` in the SDK dispatches through a global
/// `&'static dyn TimeProvider` that the *binary* crate must define via
/// `define_time_provider!`. If nobody defines it, the zeroed fat pointer
/// makes the first indirect call trap with `RuntimeError: null function`
/// (observed during boot's `try_connect`, leaving the app on the loading
/// skeleton forever). Native targets use universal-time's std path and are
/// unaffected.
#[cfg(all(feature = "web", target_family = "wasm", target_os = "unknown"))]
mod wasm_time {
    use core::time::Duration;
    use universal_time::{define_time_provider, Instant, MonotonicClock, SystemTime, WallClock};

    struct WebTimeProvider;

    /// Milliseconds from the performance time origin (page load), which the
    /// User Agent guarantees to be monotonic. Falls back to `Date.now()` in
    /// contexts without `window.performance` (e.g. some workers).
    fn monotonic_millis() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map(|p| p.now())
            .unwrap_or_else(js_sys::Date::now)
    }

    impl WallClock for WebTimeProvider {
        fn system_time(&self) -> SystemTime {
            // Wall clock from the Unix epoch; load-bearing for Timestamp::now
            // (event created_at / NIP-40 expirations) — a zeroed clock gets
            // events rejected by relays.
            SystemTime::from_unix_duration(Duration::from_secs_f64(
                js_sys::Date::now() / 1000.0,
            ))
        }
    }

    impl MonotonicClock for WebTimeProvider {
        fn instant(&self) -> Instant {
            Instant::from_ticks(Duration::from_secs_f64(monotonic_millis() / 1000.0))
        }
    }

    // Emits `#[export_name = "\n\nerror: a time provider is required..."]`
    // static __UNIVERSAL_TIME_PROVIDER: &dyn TimeProvider = &WebTimeProvider;
    // — resolved by the linker against the SDK's extern declaration.
    define_time_provider!(WebTimeProvider);
}

#[cfg(feature = "web")]
static PANIC_HOOK_IN_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "web")]
fn install_web_panic_hook() {
    console_error_panic_hook::set_once();
    let prev_hook = std::panic::take_hook();

    std::panic::set_hook(Box::new(move |info| {
        // Re-entrancy guard: a panic raised *inside* this hook (e.g. the
        // `web_sys::console::error_1` call below failing because the externref
        // table is exhausted) would otherwise turn into a double-panic and
        // abort the WASM instance with `unreachable` before any catch_unwind
        // boundary can recover the original panic. Bail silently on re-entry.
        if PANIC_HOOK_IN_PROGRESS.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        // Defense-in-depth: even if the guard races or a JS interop call below
        // panics for some other reason, catch_unwind ensures we never escalate
        // a recoverable panic into a double-panic abort.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            prev_hook(info);
            // Attribution: name every perf span that was alive when the panic
            // fired. For the AlreadyBorrowed class, the holder (a signal
            // borrow held across an await) is guaranteed to be in this set.
            let (open, previous) = crate::platform::perf::snapshot();
            log::error!(
                "PANIC CONTEXT: open perf spans={:?} previous={:?}",
                open,
                previous
            );
            persist_panic_to_local_storage(info);
        }));
        PANIC_HOOK_IN_PROGRESS.store(false, std::sync::atomic::Ordering::SeqCst);
    }));
}

#[cfg(feature = "web")]
fn persist_panic_to_local_storage(info: &std::panic::PanicHookInfo<'_>) {
    let msg = info
        .payload()
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
        .unwrap_or("<non-string panic>");
    let loc = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown>".to_string());
    let full = format!("RUST PANIC: {} at {}", msg, loc);
    let js_val: wasm_bindgen::JsValue = full.clone().into();
    web_sys::console::error_1(&js_val);
    web_sys::console::log_1(&js_val);
    if let Some(window) = web_sys::window() {
        // A panic hook must not depend on the app's storage layer: if that
        // is what panicked, the report would be lost with it.
        #[allow(
            clippy::disallowed_methods,
            reason = "panic hook: must not depend on the app's storage layer"
        )]
        if let Ok(Some(storage)) = window.local_storage() {
            let _ = storage.set_item("__rust_panic__", &full);
        }
    }
}

/// How long the post-restore watcher waits for the unified preference blob
/// loads to settle before giving up (the post-login pipeline can legitimately
/// take ~45s on a cold start: relay connect poll + NIP-65 fetch + two
/// quorum-EOSE fetches).
const PREFS_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(90);

/// Bounded second chance for the unified preference blobs after a session
/// restore.
///
/// `run_post_login_init` loads `nostr.blue/prefs` and `nostr.blue/p2p` once.
/// If either ends in `Failed` (relays not applied yet, fetch error), the
/// app-shell retry effect in `App` only covers the *legacy* NIP-78 loaders,
/// so the unified blobs stayed unloaded for the whole session — and the
/// version watchers stay disabled (`Loaded` gate). This polls both load
/// states for up to [`PREFS_RETRY_WINDOW`] and re-runs a failed load
/// exactly once per blob. Only the session restored at boot is covered; a
/// later interactive login gets a fresh `run_post_login_init`.
fn spawn_unified_prefs_load_retry() {
    use crate::stores::ui::sidebar_store::Nip78LoadState;
    #[cfg(feature = "mostro")]
    use crate::stores::user_prefs::MOSTRO_PREFS_LOAD_STATE;
    use crate::stores::user_prefs::USER_PREFS_STATE;
    let boot_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("prefs_load_retry", async move {
        const POLL_MS: u32 = 500;
        let started = universal_time::Instant::now();
        let mut retried_main = false;
        #[cfg(feature = "mostro")]
        let mut retried_mostro = false;
        loop {
            // Read-only / logged-out / superseded restore: `load_*` are no-ops there.
            if !auth_store::is_authenticated() || !auth_store::session_current(boot_gen) {
                return;
            }
            // Main first, then p2p: the main blob may restore the Mostro
            // identity the p2p blob is encrypted with.
            if !retried_main && USER_PREFS_STATE.peek().is_failed() {
                retried_main = true;
                log::info!("Retrying failed unified prefs load (nostr.blue/prefs, once)");
                let _ = crate::stores::user_prefs::load::load_user_prefs().await;
                if !auth_store::session_current(boot_gen) {
                    return;
                }
            }
            #[cfg(feature = "mostro")]
            if !retried_mostro && MOSTRO_PREFS_LOAD_STATE.peek().is_failed() {
                if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
                    retried_mostro = true;
                    log::info!("Retrying failed unified prefs load (nostr.blue/p2p, once)");
                    port.load_and_migrate_prefs().await;
                    if !auth_store::session_current(boot_gen) {
                        return;
                    }
                } else {
                    let mostro_activated = *nostrblue_core::lifecycle::MOSTRO_ACTIVATED.peek();
                    // Load the Mostro split chunk before consuming the one-shot
                    // boot retry so a not-yet-registered port never burns it.
                    if mostro_activated
                        && crate::routes::mostro_split::ensure_mostro_loaded().await
                        && auth_store::session_current(boot_gen)
                        && MOSTRO_PREFS_LOAD_STATE.peek().is_failed()
                        && let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port()
                    {
                        retried_mostro = true;
                        log::info!("Retrying failed unified prefs load (nostr.blue/p2p, once)");
                        port.load_and_migrate_prefs().await;
                        if !auth_store::session_current(boot_gen) {
                            return;
                        }
                    }
                }
            }
            let main_done = retried_main
                || !matches!(
                    &*USER_PREFS_STATE.peek(),
                    Nip78LoadState::Pending | Nip78LoadState::Loading
                );
            #[cfg(feature = "mostro")]
            let mostro_done = retried_mostro
                || !*nostrblue_core::lifecycle::MOSTRO_ACTIVATED.peek()
                || matches!(
                    &*MOSTRO_PREFS_LOAD_STATE.peek(),
                    Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
                );
            #[cfg(not(feature = "mostro"))]
            let mostro_done = true;
            if main_done && mostro_done {
                return;
            }
            if started.elapsed() > PREFS_RETRY_WINDOW {
                let main_state = USER_PREFS_STATE.peek().clone();
                #[cfg(feature = "mostro")]
                let p2p_state = MOSTRO_PREFS_LOAD_STATE.peek().clone();
                #[cfg(not(feature = "mostro"))]
                let p2p_state = Nip78LoadState::LoadedDefaults;
                log::info!(
                    "Unified prefs load retry: window elapsed (main={main_state:?}, p2p={p2p_state:?}), giving up"
                );
                return;
            }
            crate::platform::timer::sleep_ms(POLL_MS).await;
        }
    });
}

#[cfg(any(all(feature = "desktop", target_os = "linux"), test))]
fn is_trusted_desktop_media_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("dioxus") {
        return true;
    }
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority
        .split_once(':')
        .map_or(authority, |(h, _)| h)
        .to_ascii_lowercase();
    matches!(host.as_str(), "dioxus.localhost" | "localhost" | "127.0.0.1")
}

#[cfg(feature = "desktop")]
pub(crate) fn configure_desktop_webview_webrtc() {
    #[cfg(target_os = "linux")]
    {
        use dioxus::desktop::wry::WebViewExtUnix;
        use webkit2gtk::glib::object::ObjectExt;
        use webkit2gtk::{
            DeviceInfoPermissionRequest, PermissionRequestExt, SettingsExt,
            UserMediaPermissionRequest, WebViewExt,
        };

        let ctx = dioxus::desktop::window();
        let wk_view = ctx.webview.webview();
        if let Some(settings) = wk_view.settings() {
            settings.set_enable_media_stream(true);
            settings.set_enable_webrtc(true);
            log::info!("Enabled WebKitGTK media stream and WebRTC support");
        } else {
            log::warn!("WebKitGTK settings unavailable; cannot enable media stream / WebRTC");
        }

        static PERMISSION_HANDLER_INSTALLED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if !PERMISSION_HANDLER_INSTALLED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            use webkit2gtk::glib::object::Cast;
            use webkit2gtk::UserMediaPermissionRequestExt;
            wk_view.connect_permission_request(|view, req| {
                let uri = view.uri().map(|u| u.to_string()).unwrap_or_default();
                if let Some(media_req) = req.downcast_ref::<UserMediaPermissionRequest>() {
                    if !is_trusted_desktop_media_uri(&uri) {
                        log::warn!("Denied WebKitGTK media permission request from untrusted URI");
                        req.deny();
                        return true;
                    }
                    let wants_audio = media_req.is_for_audio_device();
                    let wants_video = media_req.is_for_video_device();
                    let allowed = (wants_audio || wants_video)
                        && (!wants_audio || crate::platform::webrtc::is_audio_capture_allowed())
                        && (!wants_video || crate::platform::webrtc::is_video_capture_allowed());
                    if allowed {
                        req.allow();
                    } else {
                        log::warn!(
                            "Denied ambient/uninitiated WebKitGTK UserMedia request (audio={wants_audio}, video={wants_video})"
                        );
                        req.deny();
                    }
                    return true;
                }
                if req.is::<DeviceInfoPermissionRequest>() {
                    if is_trusted_desktop_media_uri(&uri)
                        && crate::platform::webrtc::is_device_info_allowed()
                    {
                        req.allow();
                    } else {
                        log::warn!("Denied ambient/untrusted WebKitGTK DeviceInfo permission request");
                        req.deny();
                    }
                    return true;
                }
                false
            });
        }
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn apply_desktop_webview_proxy(proxy_url: Option<&str>) {
    #[cfg(target_os = "linux")]
    {
        use dioxus::desktop::wry::WebViewExtUnix;
        use webkit2gtk::{
            NetworkProxyMode, NetworkProxySettings, WebViewExt, WebsiteDataManagerExt,
        };

        let ctx = dioxus::desktop::window();
        let wk_view = ctx.webview.webview();
        let Some(data_manager) = wk_view.website_data_manager() else {
            log::warn!("WebKitGTK website_data_manager unavailable; cannot apply WebView proxy");
            return;
        };
        match proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(url) => {
                let mut settings = NetworkProxySettings::new(
                    Some(url),
                    &[
                        "localhost",
                        "*.localhost",
                        "127.0.0.1",
                        "::1",
                        "dioxus.localhost",
                        "nsite.localhost",
                    ],
                );
                data_manager
                    .set_network_proxy_settings(NetworkProxyMode::Custom, Some(&mut settings));
                let safe_url = crate::platform::http::redact_proxy_url(url);
                log::info!("Applied WebKitGTK WebView proxy via {safe_url}");
            }
            None => {
                data_manager.set_network_proxy_settings(NetworkProxyMode::Default, None);
                log::info!("Cleared WebKitGTK WebView proxy (default mode)");
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = proxy_url;
    }
}

#[cfg(feature = "desktop")]
fn resolve_desktop_bundled_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    if path.contains("..") || path.contains('\\') || path.contains('\0') {
        return None;
    }
    match path {
        "/vendor/hls.min.js" => Some((
            "application/javascript; charset=utf-8",
            include_bytes!("../public/vendor/hls.min.js").as_slice(),
        )),
        "/vendor/mermaid.min.js" => Some((
            "application/javascript; charset=utf-8",
            include_bytes!("../public/vendor/mermaid.min.js").as_slice(),
        )),
        "/pieces/chess/b-black.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/b-black.svg").as_slice(),
        )),
        "/pieces/chess/b-white.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/b-white.svg").as_slice(),
        )),
        "/pieces/chess/k-black.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/k-black.svg").as_slice(),
        )),
        "/pieces/chess/k-white.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/k-white.svg").as_slice(),
        )),
        "/pieces/chess/n-black.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/n-black.svg").as_slice(),
        )),
        "/pieces/chess/n-white.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/n-white.svg").as_slice(),
        )),
        "/pieces/chess/p-black.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/p-black.svg").as_slice(),
        )),
        "/pieces/chess/p-white.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/p-white.svg").as_slice(),
        )),
        "/pieces/chess/q-black.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/q-black.svg").as_slice(),
        )),
        "/pieces/chess/q-white.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/q-white.svg").as_slice(),
        )),
        "/pieces/chess/r-black.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/r-black.svg").as_slice(),
        )),
        "/pieces/chess/r-white.svg" => Some((
            "image/svg+xml",
            include_bytes!("../public/pieces/chess/r-white.svg").as_slice(),
        )),
        _ => None,
    }
}

#[cfg(feature = "desktop")]
fn respond_desktop_bundled_asset(
    request: dioxus::desktop::AssetRequest,
    responder: dioxus::desktop::RequestAsyncResponder,
) {
    use dioxus::desktop::wry::http::{Method, Response, StatusCode};
    use std::borrow::Cow;

    let method = request.method();
    if *method != Method::GET && *method != Method::HEAD {
        if let Ok(resp) = Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(Cow::Borrowed(b"Method Not Allowed".as_slice()))
        {
            responder.respond(resp);
        }
        return;
    }

    let response = if let Some((mime, bytes)) = resolve_desktop_bundled_asset(request.uri().path()) {
        let body = if *method == Method::HEAD {
            Cow::Borrowed(b"".as_slice())
        } else {
            Cow::Borrowed(bytes)
        };
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", mime)
            .header("X-Content-Type-Options", "nosniff")
            .header("Access-Control-Allow-Origin", "*")
            .body(body)
    } else {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(Cow::Borrowed(b"Not Found".as_slice()))
    };
    if let Ok(resp) = response {
        responder.respond(resp);
    }
}

#[component]
fn App() -> Element {
    // Hydrate device-local privacy lock state synchronously BEFORE `<Router>`
    // mounts so deep links never flash unlocked content on cold start.
    use_hook(|| {
        stores::privacy_lock::init_privacy_lock_sync();
    });
    // Register static allowlisted Desktop asset handlers for `/vendor/*`
    // (`hls.min.js`, `mermaid.min.js`) and `/pieces/chess/*.svg` (zero
    // filesystem access / path traversal) before `<Router>` mounts.
    #[cfg(feature = "desktop")]
    {
        dioxus::desktop::use_asset_handler("vendor", respond_desktop_bundled_asset);
        dioxus::desktop::use_asset_handler("pieces", respond_desktop_bundled_asset);
    }
    // Apply any pre-hydrated desktop WebView proxy synchronously during the
    // initial VirtualDom rebuild (which runs strictly before
    // `wry_queue.send_edits()` mounts `<Router>` or loads external media).
    #[cfg(feature = "desktop")]
    use_hook(|| {
        if let Some(proxy_url) = crate::platform::webview_proxy::current_webview_proxy_url() {
            apply_desktop_webview_proxy(Some(&proxy_url));
        }
        configure_desktop_webview_webrtc();
    });
    services::scheduler::use_background_scheduler();
    services::sync::use_sync_service();
    #[cfg(feature = "native")]
    stores::downloads::sync::use_downloads_service();
    use_effect(move || {
        spawn(async move {
            stores::ui::scroll_restore::setup_popstate_flag().await;
            stores::ui::scroll_restore::setup_scroll_tracker().await;
            stores::ui::online_status::setup_online_status().await;
        });
    });
    // Process-global hooks/background loops run strictly once per OS process,
    // whereas per-VirtualDom GlobalSignal hydration runs once per `App` mount so
    // an Android Activity/VirtualDom recreated inside the same process hydrates
    // cleanly instead of being permanently bricked by a process-global static.
    let vdom_initialized = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(false)));
    use_effect(move || {
        if vdom_initialized.replace(true) {
            return;
        }

        static PROCESS_HOOKS_INIT: std::sync::Once = std::sync::Once::new();
        PROCESS_HOOKS_INIT.call_once(|| {
            stores::nostr_client::set_blossom_servers_provider(stores::blossom_store::get_servers);
            nostrblue_core::lifecycle::register_main_prefs_sync_hook(|| {
                crate::stores::user_prefs::blob::cache_main_prefs_snapshot();
                if crate::stores::auth_store::is_authenticated() {
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "vertical_prefs_sync",
                        async move {
                            crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
                        },
                    );
                }
            });
            crate::platform::secure_storage::register_vault_state_change_hook(|| {
                if dioxus::core::Runtime::try_current().is_some() {
                    components::web_vault_modal::refresh_web_vault_signals();
                }
            });
        });

        // Main-thread stall detector runs per-VirtualDom with a generation-checked
        // RAII Drop guard so Android Activity recreation cleanly restarts it (`W3-P1-03`).
        spawn_vdom_stall_detector();

        theme_store::init_theme();
        auth_store::init_auth();
        // Always hydrate device-local Tor / SOCKS5 proxy BEFORE cached prefs
        // hydration or client creation so returning users never bypass proxy.
        settings_store::init_device_proxy_from_storage();
        if !stores::user_prefs::blob::init_main_prefs_from_cache() {
            sidebar_store::init_sidebar_from_cache();
            reactions_store::init_reactions_from_cache();
            settings_store::init_settings_from_cache();
        }
        relay::init_local_relays_from_cache();
        // Initialize app-wide display locale (saved preference or system/browser auto-detect).
        stores::ui::i18n::init_locale();
        #[cfg(feature = "native")]
        stores::downloads::store::init_downloads();
        spawn(async move {
            let vault_status = crate::platform::secure_storage::init_web_vault().await;
            let vault_locked = vault_status
                == crate::platform::secure_storage::WebVaultInitStatus::LockedPassphrase;
            // Record deferred boot restore BEFORE surfacing the unlock modal so an
            // immediate unlock cannot race `initialize_client()` and miss restore.
            if vault_locked {
                log::info!("Web vault is locked; waiting for passphrase/PIN unlock before restoring session");
                components::web_vault_modal::mark_boot_restore_deferred();
            }
            components::web_vault_modal::refresh_web_vault_signals();
            // Activate the lazy Mostro split chunk on boot only when the user
            // has local Mostro keys/trades/config or a `/mostro` deep-link
            // (and only after WebCrypto vault init if unlocked).
            if !vault_locked {
                #[cfg(feature = "mostro")]
                routes::mostro_split::maybe_activate_mostro_from_local_state();
            }
            let client_ready = if let Some(existing_client) = nostr_client::get_client() {
                // Process-global client already exists from a previous VirtualDom
                // (e.g. Android Activity recreated after backgrounding): re-hydrate
                // this VirtualDom's reactive signals AND restart VirtualDom-bound
                // background loops cleanly without tripping `initialize_client()`'s OnceLock.
                log::info!("Re-hydrating Nostr client signals for recreated VirtualDom");
                *nostr_client::NOSTR_CLIENT.write() = Some(existing_client.clone());
                *nostr_client::CLIENT_INITIALIZED.write() = true;
                nostr_client::ensure_vdom_background_loops(existing_client);
                nostr_client::notify_readiness_gates();
                Ok(())
            } else {
                nostr_client::initialize_client().await.map(|_| ())
            };
            match client_ready {
                Ok(()) => {
                    log::info!("Nostr client initialized");
                    if !vault_locked {
                        auth_store::restore_session_async().await;
                        // The boot-time restore has returned on every path
                        // (signer attached, password prompt raised, or restore
                        // failed): pre-signer waits may now conclude "no
                        // signer" without racing the restore.
                        *crate::stores::user_prefs::AUTH_RESTORING.write() = false;
                        nostr_client::notify_readiness_gates();
                    }
                    if !auth_store::PASSWORD_PROMPT.peek().required
                        && *nostr_client::HAS_SIGNER.peek()
                    {
                        spawn_unified_prefs_load_retry();
                    }
                    // Mostro + Cashu terms checks moved into `run_post_login_init`
                    // (after `wait_for_user_relays`) so the kind 30078 fetches hit
                    // the user's NIP-65 outbox relays. Running them here raced the
                    // relay-pool population in `set_signer` and could return false
                    // negatives on NIP-46/55 logins, forcing a re-prompt.
                    if !vault_locked
                        && auth_store::is_authenticated()
                        && *nostr_client::HAS_SIGNER.peek()
                        && !auth_store::PASSWORD_PROMPT.peek().required
                        && !nwc_store::is_connected_or_connecting()
                    {
                        nwc_store::restore_connection().await;
                    }
                }
                Err(e) => {
                    log::error!("Failed to initialize client: {}", e);
                    *nostr_client::CLIENT_INITIALIZED.write() = true;
                    // No session can be restored without a client: release
                    // the boot-time pre-signer waiters.
                    *crate::stores::user_prefs::AUTH_RESTORING.write() = false;
                    nostr_client::notify_readiness_gates();
                }
            }
        });
    });
    let last_prefs_retry_ms = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u64)));
    use_effect(use_reactive(
        (
            &*nostr_client::RELAY_CONNECTED.read(),
            &auth_store::AUTH_STATE.read().is_authenticated,
            &*nostr_client::HAS_SIGNER.read(),
            &auth_store::PASSWORD_PROMPT.read().required,
        ),
        move |(connected, is_authenticated, has_signer, password_required)| {
            if !connected || !is_authenticated || !has_signer || password_required {
                return;
            }
            // The trigger and the retry share one rule — a legacy loader is
            // only a source while its slot's unified blob was not applied —
            // and both live with that rule (`user_prefs::migration`). `peek()`
            // (not `read()`) so this check does not subscribe the effect to
            // the state signals: every transition would otherwise re-trigger
            // it, in a tight retry loop.
            if !crate::stores::user_prefs::migration::legacy_load_failed() {
                return;
            }
            // Backoff: don't retry more than once per 60s, even if
            // RELAY_CONNECTED flaps from the health poll.
            let now = crate::platform::timestamp::now_millis();
            let last = last_prefs_retry_ms.get();
            if now.wrapping_sub(last) < 60_000 {
                return;
            }
            last_prefs_retry_ms.set(now);

            log::info!("Retrying failed NIP-78 loads");
            spawn(async move {
                crate::stores::user_prefs::migration::retry_failed_legacy_loads().await;
            });
        },
    ));
    let tailwind_css: Option<Asset> = option_asset!("/public/tailwind.css");
    rsx! {
        if let Some(css) = tailwind_css {
            document::Stylesheet { href: css }
        }
        hooks::GlobalInteractionProcessor {}
        AppLockOverlayCleaner {}
        components::PrivacyLockGate {
            scope: stores::privacy_lock::LockScope::App,
            label: Some("nostr.blue".to_string()),
            ToastProvider {
                Router::<routes::Route> {}
                components::password_modal::PasswordModal {}
                components::web_vault_modal::WebVaultUnlockModal {}
                {
                    #[cfg(any(
                        feature = "cashu",
                        feature = "mostro",
                        feature = "scruple",
                        feature = "bch",
                        feature = "btc",
                        feature = "spark"
                    ))]
                    {
                        rsx! { components::FundsKeyModal {} }
                    }
                    #[cfg(not(any(
                        feature = "cashu",
                        feature = "mostro",
                        feature = "scruple",
                        feature = "bch",
                        feature = "btc",
                        feature = "spark"
                    )))]
                    {
                        rsx! {}
                    }
                }
                components::nip46_overlay::Nip46Overlay {}
                components::MediaLightbox {}
                components::GlobalToastDrainer {}
            }
        }
    }
}

/// Zero-DOM root watcher that closes open media/shell overlays whenever the
/// `App` Privacy Lock scope transitions to locked, preventing stale overlays
/// from persisting or flashing back into view on unlock.
#[component]
fn AppLockOverlayCleaner() -> Element {
    let app_locked =
        stores::privacy_lock::is_scope_locked_tracked(stores::privacy_lock::LockScope::App);
    use_effect(use_reactive(&app_locked, move |locked| {
        if locked {
            if stores::media::LIGHTBOX_STATE.peek().is_open {
                stores::media::close_lightbox();
            }
            #[cfg(any(
                feature = "cashu",
                feature = "mostro",
                feature = "scruple",
                feature = "bch",
                feature = "btc",
                feature = "spark"
            ))]
            if *stores::onboarding::FUNDS_KEY_MODAL_OPEN.peek() {
                *stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = false;
            }
            stores::ui::back_navigation::close_create_launcher();
            stores::ui::back_navigation::close_account_switcher();
            if *stores::ui::back_navigation::ALL_APPS_OPEN.peek() {
                *stores::ui::back_navigation::ALL_APPS_OPEN.write() = false;
            }
            if *stores::ui::back_navigation::MOBILE_SIDEBAR_OPEN.peek() {
                *stores::ui::back_navigation::MOBILE_SIDEBAR_OPEN.write() = false;
            }
            if *stores::ui::back_navigation::MOBILE_SEARCH_OPEN.peek() {
                *stores::ui::back_navigation::MOBILE_SEARCH_OPEN.write() = false;
            }
        }
    }));
    rsx! {}
}

/// Spawn the main-thread stall detector bound to the active `VirtualDom` with
/// a generation-checked `AtomicU64` RAII `Drop` guard so Android Activity
/// recreation cleanly restarts it (`W3-P1-03`).
fn spawn_vdom_stall_detector() {
    use std::sync::atomic::{AtomicU64, Ordering};

    static STALL_DETECTOR_NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    static STALL_DETECTOR_RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

    let my_gen = STALL_DETECTOR_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if STALL_DETECTOR_RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    struct StallDetectorGuard(u64);
    impl Drop for StallDetectorGuard {
        fn drop(&mut self) {
            let _ = STALL_DETECTOR_RUNNING_GEN.compare_exchange(
                self.0,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let guard = StallDetectorGuard(my_gen);
    crate::platform::spawn::spawn_forever_catch_unwind(
        "main-thread-stall-detector",
        async move {
            let _guard = guard;
            const TICK_MS: u64 = 500;
            const SPIKE_MS: u64 = 2_000;
            const WINDOW_TICKS: u32 = 20; // 10s at 500ms
            const WINDOW_BUDGET_MS: u64 = 1_000;
            let mut last_tick = universal_time::Instant::now();
            let mut window_tick: u32 = 0;
            let mut window_slip_ms: u64 = 0;
            loop {
                crate::platform::timer::sleep_ms(TICK_MS as u32).await;
                let elapsed = last_tick.elapsed();
                last_tick = universal_time::Instant::now();
                let slip_ms = elapsed.as_millis().saturating_sub(TICK_MS.into()) as u64;
                window_slip_ms = window_slip_ms.saturating_add(slip_ms);
                if elapsed.as_millis() > SPIKE_MS.into() {
                    let (open, previous) = crate::platform::perf::snapshot();
                    log::warn!(
                        "MAIN THREAD STALL: event loop slipped {}ms — interactions were blocked (open={:?} prev={:?})",
                        elapsed.as_millis(),
                        open,
                        previous
                    );
                }
                window_tick += 1;
                if window_tick >= WINDOW_TICKS {
                    if window_slip_ms > WINDOW_BUDGET_MS {
                        log::info!(
                            "EVENT LOOP LAG BUDGET: {}ms slipped in the last 10s window (>10% of wall time)",
                            window_slip_ms
                        );
                    }
                    window_tick = 0;
                    window_slip_ms = 0;
                }
            }
        },
    );
}

#[cfg(test)]
mod desktop_media_origin_tests {
    use super::is_trusted_desktop_media_uri;

    #[test]
    fn allows_only_trusted_local_app_origins() {
        assert!(is_trusted_desktop_media_uri("dioxus://index.html/dms"));
        assert!(is_trusted_desktop_media_uri("https://dioxus.localhost/dms"));
        assert!(is_trusted_desktop_media_uri("http://localhost:8080/dms"));
        assert!(is_trusted_desktop_media_uri("http://127.0.0.1:8080/"));

        assert!(!is_trusted_desktop_media_uri("nsite://s-0123456789abcdef0123456789abcdef/"));
        assert!(!is_trusted_desktop_media_uri("https://nsite.localhost/s-0123/"));
        assert!(!is_trusted_desktop_media_uri("https://nsite.s-0123.localhost/"));
        assert!(!is_trusted_desktop_media_uri("http://localhost@evil.example/"));
        assert!(!is_trusted_desktop_media_uri("https://evil.example/"));
        assert!(!is_trusted_desktop_media_uri(""));
    }
}

#[cfg(all(test, feature = "desktop"))]
mod desktop_bundled_asset_tests {
    use super::resolve_desktop_bundled_asset;

    #[test]
    fn serves_allowlisted_vendor_and_chess_assets() {
        for js_path in ["/vendor/hls.min.js", "/vendor/mermaid.min.js"] {
            let (mime, bytes) =
                resolve_desktop_bundled_asset(js_path).expect("vendor JS should resolve");
            assert_eq!(mime, "application/javascript; charset=utf-8");
            assert!(!bytes.is_empty());
        }

        for piece in ["b", "k", "n", "p", "q", "r"] {
            for color in ["black", "white"] {
                let path = format!("/pieces/chess/{piece}-{color}.svg");
                let (mime, bytes) =
                    resolve_desktop_bundled_asset(&path).expect("chess SVG should resolve");
                assert_eq!(mime, "image/svg+xml");
                assert!(!bytes.is_empty());
            }
        }
    }

    #[test]
    fn rejects_traversal_and_unknown_paths() {
        for bad in [
            "",
            "/",
            "/vendor/../Cargo.toml",
            "/vendor/%2e%2e/Cargo.toml",
            "/vendor\\hls.min.js",
            "/vendor/unknown.js",
            "/pieces/chess/../k-white.svg",
            "/pieces/chess/z-white.svg",
            "/pieces/chess/k-white.svg\0",
        ] {
            assert!(
                resolve_desktop_bundled_asset(bad).is_none(),
                "path {bad:?} must be rejected"
            );
        }
    }
}
