//! Cross-platform OS / browser notification dispatch.
//!
//! Used by Mentions, Replies, Zaps, Direct Messages, and P2P Trade alerts:
//! - **Web (WASM)**: Uses the Web Notifications API (`Notification`) or active
//!   Service Worker `showNotification` when permission is granted, skipping
//!   foreground alerts unless `force_when_visible` is set.
//! - **Desktop**: Uses `notify-rust` (`MIT OR Apache-2.0`) for native desktop
//!   notifications.
//! - **Android (`mobile_platform`)**: Invokes `MainActivity.showLocalNotification`
//!   via JNI when available (gracefully clearing `NoSuchMethodError` if absent).

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use tokio::sync::Notify;

/// Maximum number of unread notification route clicks buffered before the
/// oldest entry is evicted.
const MAX_PENDING_NOTIFICATION_ROUTES: usize = 32;

/// Maximum accepted byte length for an in-app notification route path.
const MAX_NOTIFICATION_ROUTE_LEN: usize = 2048;

static PENDING_NOTIFICATION_ROUTES: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static PENDING_NOTIFICATION_ROUTE_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Validate and sanitize an in-app route path attached to an OS / browser
/// notification click.
///
/// Rejects empty paths, non-root-relative URLs, protocol-relative (`//`) or
/// backslash-prefixed open redirects, external/script schemes (`http://`,
/// `https://`, `javascript:`, `vbscript:`, `data:`), private keys (`nsec1`),
/// control characters, and bidirectional override characters.
pub fn sanitize_notification_route(raw: &str) -> Option<String> {
    if raw.chars().any(|c| {
        c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NOTIFICATION_ROUTE_LEN {
        return None;
    }
    if !trimmed.starts_with('/') || trimmed.starts_with("//") || trimmed.contains('\\') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("javascript:")
        || lower.contains("vbscript:")
        || lower.contains("data:")
        || lower.contains("nsec1")
    {
        return None;
    }
    let path_only = lower.split(['?', '#']).next().unwrap_or("");
    if path_only.contains("://")
        || path_only.starts_with("/http:")
        || path_only.starts_with("/https:")
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Queue a sanitized in-app route path from a notification click so the active
/// Dioxus root scope (`LayoutBackgroundWatchers`) can navigate safely via
/// `use_navigator()` instead of calling router APIs outside a component scope.
pub fn push_pending_notification_route(path: String) {
    let Some(clean) = sanitize_notification_route(&path) else {
        log::warn!("Ignored unsafe notification route path");
        return;
    };
    {
        let mut q = PENDING_NOTIFICATION_ROUTES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while q.len() >= MAX_PENDING_NOTIFICATION_ROUTES {
            q.pop_front();
        }
        q.push_back(clean);
    }
    PENDING_NOTIFICATION_ROUTE_NOTIFY.notify_waiters();
}

/// Pop the next queued notification route path in FIFO order, if any.
pub fn take_pending_notification_route() -> Option<String> {
    PENDING_NOTIFICATION_ROUTES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop_front()
}

/// Await the next queued notification route path without losing notifications
/// pushed between the empty check and `.await`.
pub async fn wait_for_pending_notification_route() -> String {
    loop {
        let mut notified = std::pin::pin!(PENDING_NOTIFICATION_ROUTE_NOTIFY.notified());
        notified.as_mut().enable();
        if let Some(route) = take_pending_notification_route() {
            return route;
        }
        notified.await;
    }
}

/// Logical notification category used for tag grouping and routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    Mention,
    Reply,
    DirectMessage,
    Zap,
    Trade,
    Calendar,
    Reaction,
    Repost,
    General,
}

impl NotifyKind {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Mention => "nostr-mention",
            Self::Reply => "nostr-reply",
            Self::DirectMessage => "nostr-dm",
            Self::Zap => "nostr-zap",
            Self::Trade => "mostro",
            Self::Calendar => "nostr-calendar",
            Self::Reaction => "nostr-reaction",
            Self::Repost => "nostr-repost",
            Self::General => "nostr-general",
        }
    }
}

/// Cross-platform OS / browser notification permission state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationPermissionState {
    Granted,
    Denied,
    Default,
    Unsupported,
}

/// Strip control characters / bidi overrides and clamp length for OS banners.
pub fn sanitize_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(max_chars).collect();
    if collapsed.chars().count() > max_chars && max_chars > 1 {
        out.pop();
        out.push('…');
    }
    out
}

/// Returns true when the current browser tab / document is hidden or unfocused.
/// On native platforms, returns true so OS notifications are delivered normally.
pub fn is_page_hidden() -> bool {
    #[cfg(feature = "web")]
    {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }
    #[cfg(not(feature = "web"))]
    {
        true
    }
}

/// Query the current OS / browser notification permission state.
pub fn permission_state() -> NotificationPermissionState {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let Some(window) = web_sys::window() else {
            return NotificationPermissionState::Unsupported;
        };
        let Ok(notification_ctor) = js_sys::Reflect::get(&window, &"Notification".into()) else {
            return NotificationPermissionState::Unsupported;
        };
        if notification_ctor.is_undefined() {
            return NotificationPermissionState::Unsupported;
        }
        let permission = js_sys::Reflect::get(&notification_ctor, &"permission".into())
            .ok()
            .and_then(|p| p.as_string());
        match permission.as_deref() {
            Some("granted") => NotificationPermissionState::Granted,
            Some("denied") => NotificationPermissionState::Denied,
            Some("default") => NotificationPermissionState::Default,
            _ => NotificationPermissionState::Unsupported,
        }
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        NotificationPermissionState::Default
    }
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::JValue;
        let granted = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::find_app_class(env, context, android_jni::MAIN_ACTIVITY_CLASS)
                .ok_or_else(|| "MainActivity class not found".to_string())?;
            env.call_static_method(
                cls,
                "hasNotificationPermission",
                "(Landroid/content/Context;)Z",
                &[JValue::Object(context)],
            )
            .map_err(|e| android_jni::jni_err(env, e))?
            .z()
            .map_err(|e| android_jni::jni_err(env, e))
        })
        .unwrap_or(false);
        if granted {
            NotificationPermissionState::Granted
        } else {
            NotificationPermissionState::Default
        }
    }
    #[cfg(feature = "desktop")]
    {
        NotificationPermissionState::Granted
    }
}

/// Check whether OS / browser notification permission is currently granted.
pub fn has_permission() -> bool {
    permission_state() == NotificationPermissionState::Granted
}

/// Start the Android opt-in background relay notification foreground service
/// (`NotificationRelayService` via `MainActivity.startNotificationRelayService`).
/// No-op on non-Android platforms.
pub fn start_background_relay_service() {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::JValue;
        let res = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::find_app_class(env, context, android_jni::MAIN_ACTIVITY_CLASS)
                .ok_or_else(|| "MainActivity class not found".to_string())?;
            env.call_static_method(
                cls,
                "startNotificationRelayService",
                "(Landroid/content/Context;)V",
                &[JValue::Object(context)],
            )
            .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(())
        });
        if let Err(e) = res {
            log::debug!("Android startNotificationRelayService skipped: {e}");
        }
    }
}

/// Stop the Android opt-in background relay notification foreground service.
/// No-op on non-Android platforms.
pub fn stop_background_relay_service() {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::JValue;
        let res = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::find_app_class(env, context, android_jni::MAIN_ACTIVITY_CLASS)
                .ok_or_else(|| "MainActivity class not found".to_string())?;
            env.call_static_method(
                cls,
                "stopNotificationRelayService",
                "(Landroid/content/Context;)V",
                &[JValue::Object(context)],
            )
            .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(())
        });
        if let Err(e) = res {
            log::debug!("Android stopNotificationRelayService skipped: {e}");
        }
    }
}

/// Request notification permission from the user (no-op on desktop).
pub fn request_permission() {
    #[cfg(feature = "web")]
    {
        use wasm_bindgen::JsCast;
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(notification_ctor) = js_sys::Reflect::get(&window, &"Notification".into()) else {
            return;
        };
        if notification_ctor.is_undefined() {
            return;
        }
        let request_fn = js_sys::Reflect::get(&notification_ctor, &"requestPermission".into())
            .ok()
            .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
        if let Some(req) = request_fn {
            let _ = req.call0(&notification_ctor);
        }
    }
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni;
        use jni::objects::JValue;
        let _ = android_jni::with_attached_env(|env, context| {
            let cls = android_jni::find_app_class(env, context, android_jni::MAIN_ACTIVITY_CLASS)
                .ok_or_else(|| "MainActivity class not found".to_string())?;
            env.call_static_method(
                cls,
                "requestNotificationPermission",
                "(Landroid/content/Context;)V",
                &[JValue::Object(context)],
            )
            .map_err(|e| android_jni::jni_err(env, e))?;
            Ok(())
        });
    }
}

/// Dispatch a DM or Marmot encrypted-group OS notification with conversation metadata.
///
/// On Android (`mobile_platform`), routes through `MainActivity.postConversationNotification`
/// so notifications land on the dedicated `CHANNEL_DMS` / `CHANNEL_MARMOT` channels with
/// `VISIBILITY_PRIVATE`, redacted lockscreen public version, "Mark Read", and Privacy-Lock-gated
/// inline `RemoteInput` quick-reply. On Web and Desktop, delegates to [`send`].
pub fn send_conversation(
    is_marmot_group: bool,
    conversation_id: &str,
    event_id: Option<&str>,
    sender_name: &str,
    preview_text: &str,
    target_path: Option<&str>,
    force_when_visible: bool,
) {
    let clean_sender = sanitize_text(sender_name, 80);
    let clean_preview = sanitize_text(preview_text, 180);
    if clean_sender.is_empty() && clean_preview.is_empty() {
        return;
    }

    #[cfg(feature = "mobile_platform")]
    {
        let _ = force_when_visible;
        send_android_conversation(
            is_marmot_group,
            conversation_id,
            event_id,
            &clean_sender,
            &clean_preview,
            target_path,
        );
    }

    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = (is_marmot_group, conversation_id, event_id);
        send(
            NotifyKind::DirectMessage,
            &clean_sender,
            &clean_preview,
            target_path,
            force_when_visible,
        );
    }
}

/// Dispatch an OS / browser notification.
///
/// When `force_when_visible` is `false`, web notifications are suppressed while
/// the tab is actively focused so the user is not spammed by banners for items
/// already visible in-app.
pub fn send(
    kind: NotifyKind,
    title: &str,
    body: &str,
    target_path: Option<&str>,
    force_when_visible: bool,
) {
    let clean_title = sanitize_text(title, 80);
    let clean_body = sanitize_text(body, 180);
    if clean_title.is_empty() && clean_body.is_empty() {
        return;
    }

    #[cfg(feature = "web")]
    {
        if !force_when_visible && !is_page_hidden() {
            return;
        }
        send_web(kind, &clean_title, &clean_body, target_path);
    }

    #[cfg(feature = "desktop")]
    {
        let _ = (kind, force_when_visible);
        send_desktop(&clean_title, &clean_body, target_path);
    }

    #[cfg(feature = "mobile_platform")]
    {
        let _ = force_when_visible;
        send_android(kind, &clean_title, &clean_body, target_path);
    }
}

#[cfg(feature = "web")]
fn send_web(kind: NotifyKind, title: &str, body: &str, target_path: Option<&str>) {
    use wasm_bindgen::JsCast;

    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(notification_ctor) = js_sys::Reflect::get(&window, &"Notification".into()) else {
        return;
    };
    if notification_ctor.is_undefined() {
        return;
    }
    let permission = js_sys::Reflect::get(&notification_ctor, &"permission".into())
        .ok()
        .and_then(|p| p.as_string());
    if permission.as_deref() != Some("granted") {
        return;
    }

    let opts = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&opts, &"body".into(), &wasm_bindgen::JsValue::from_str(body));
    let _ = js_sys::Reflect::set(
        &opts,
        &"tag".into(),
        &wasm_bindgen::JsValue::from_str(kind.tag()),
    );
    let _ = js_sys::Reflect::set(
        &opts,
        &"icon".into(),
        &wasm_bindgen::JsValue::from_str("/icons/icon-192.png"),
    );
    let safe_path = target_path.and_then(sanitize_notification_route);
    if let Some(ref path) = safe_path {
        let data = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&data, &"url".into(), &wasm_bindgen::JsValue::from_str(path));
        let _ = js_sys::Reflect::set(&opts, &"data".into(), &data);
    }

    let Ok(ctor_fn) = notification_ctor.dyn_into::<js_sys::Function>() else {
        return;
    };
    let args = js_sys::Array::new();
    args.push(&wasm_bindgen::JsValue::from_str(title));
    args.push(&opts);
    if let Ok(notif_obj) = js_sys::Reflect::construct(&ctor_fn, &args) {
        let onclick = wasm_bindgen::closure::Closure::once_into_js(move || {
            if let Some(win) = web_sys::window() {
                let _ = win.focus();
            }
            if let Some(path) = safe_path {
                push_pending_notification_route(path);
            }
        });
        let _ = js_sys::Reflect::set(&notif_obj, &"onclick".into(), &onclick);
    }
}

#[cfg(feature = "desktop")]
fn send_desktop(title: &str, body: &str, target_path: Option<&str>) {
    use notify_rust::Notification;
    let title = title.to_string();
    let body = body.to_string();
    let safe_path = target_path.and_then(sanitize_notification_route);
    let _ = std::thread::Builder::new()
        .name("nb-desktop-notify".to_string())
        .spawn(move || {
            let mut notif = Notification::new();
            notif.appname("nostr.blue").summary(&title).body(&body);
            #[cfg(target_os = "linux")]
            notif.action("default", "Open");
            match notif.show() {
                Ok(handle) => {
                    #[cfg(target_os = "linux")]
                    {
                        handle.wait_for_action(|action| {
                            if action == "default" {
                                if let Some(ref path) = safe_path {
                                    crate::desktop_commands::send_desktop_command(
                                        crate::desktop_commands::DesktopCommand::Navigate(
                                            path.clone(),
                                        ),
                                    );
                                } else {
                                    crate::desktop_commands::send_desktop_command(
                                        crate::desktop_commands::DesktopCommand::ShowWindow,
                                    );
                                }
                            }
                        });
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        let _ = (handle, safe_path);
                    }
                }
                Err(e) => {
                    log::warn!("Desktop notification failed: {e}");
                }
            }
        });
}

#[cfg(feature = "mobile_platform")]
fn conversation_notification_id(is_marmot_group: bool, conversation_id: &str) -> i32 {
    // Deterministic positive ID >= 20_000 (avoids colliding with FGS IDs 4401..4410).
    let mut hash: u32 = 2_166_136_261;
    let prefix = if is_marmot_group { b"marmot:" as &[u8] } else { b"dm:" as &[u8] };
    for &b in prefix.iter().chain(conversation_id.as_bytes()) {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16_777_619);
    }
    ((hash & 0x00FF_FFFF) as i32) + 20_000
}

#[cfg(feature = "mobile_platform")]
fn send_android_conversation(
    is_marmot_group: bool,
    conversation_id: &str,
    event_id: Option<&str>,
    sender_name: &str,
    preview_text: &str,
    target_path: Option<&str>,
) {
    use crate::android_jni;
    use jni::objects::{JObject, JValue};

    let notif_id = conversation_notification_id(is_marmot_group, conversation_id);
    let default_route = if is_marmot_group { "/marmot" } else { "/dms" };
    let route = target_path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or(default_route);

    let res = android_jni::with_attached_env(|env, context| {
        let cls = android_jni::main_activity_class(env, context)?;
        let j_convo = env
            .new_string(conversation_id)
            .map_err(|e| android_jni::jni_err(env, e))?;
        let j_event: JObject = match event_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(eid) => env
                .new_string(eid)
                .map_err(|e| android_jni::jni_err(env, e))?
                .into(),
            None => JObject::null(),
        };
        let j_sender = env
            .new_string(sender_name)
            .map_err(|e| android_jni::jni_err(env, e))?;
        let j_preview = env
            .new_string(preview_text)
            .map_err(|e| android_jni::jni_err(env, e))?;
        let j_route = env
            .new_string(route)
            .map_err(|e| android_jni::jni_err(env, e))?;
        env.call_static_method(
            &cls,
            "postConversationNotification",
            "(Landroid/content/Context;IZLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(context),
                JValue::Int(notif_id),
                JValue::Bool(u8::from(is_marmot_group)),
                JValue::Object(&j_convo),
                JValue::Object(&j_event),
                JValue::Object(&j_sender),
                JValue::Object(&j_preview),
                JValue::Object(&j_route),
            ],
        )
        .map_err(|e| android_jni::jni_err(env, e))?;
        Ok(())
    });
    if let Err(e) = res {
        log::debug!("Android postConversationNotification fallback to local alert: {e}");
        send_android(NotifyKind::DirectMessage, sender_name, preview_text, Some(route));
    }
}

#[cfg(feature = "mobile_platform")]
fn send_android(kind: NotifyKind, title: &str, body: &str, target_path: Option<&str>) {
    use crate::android_jni;
    use jni::objects::JValue;

    let tag = kind.tag();
    let path = target_path.unwrap_or("/notifications");
    let res = android_jni::with_attached_env(|env, context| {
        let cls = android_jni::find_app_class(env, context, android_jni::MAIN_ACTIVITY_CLASS)
            .ok_or_else(|| "MainActivity class not found".to_string())?;
        let j_title = env
            .new_string(title)
            .map_err(|e| android_jni::jni_err(env, e))?;
        let j_body = env
            .new_string(body)
            .map_err(|e| android_jni::jni_err(env, e))?;
        let j_tag = env
            .new_string(tag)
            .map_err(|e| android_jni::jni_err(env, e))?;
        let j_path = env
            .new_string(path)
            .map_err(|e| android_jni::jni_err(env, e))?;
        env.call_static_method(
            cls,
            "showLocalNotification",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(context),
                JValue::Object(&j_title),
                JValue::Object(&j_body),
                JValue::Object(&j_tag),
                JValue::Object(&j_path),
            ],
        )
        .map_err(|e| android_jni::jni_err(env, e))?;
        Ok(())
    });
    if let Err(e) = res {
        log::debug!("Android local notification bridge skipped: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_text_strips_controls_and_clamps() {
        let raw = "Hello\u{202e}\n\t  world   from\x00nostr";
        assert_eq!(sanitize_text(raw, 80), "Hello world from nostr");
        assert_eq!(sanitize_text("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn notify_kind_tags_are_distinct() {
        assert_eq!(NotifyKind::Mention.tag(), "nostr-mention");
        assert_eq!(NotifyKind::DirectMessage.tag(), "nostr-dm");
        assert_eq!(NotifyKind::Trade.tag(), "mostro");
        assert_eq!(NotifyKind::Calendar.tag(), "nostr-calendar");
    }

    #[test]
    fn sanitize_notification_route_rejects_unsafe_paths_and_allows_in_app_routes() {
        assert_eq!(
            sanitize_notification_route("/notifications").as_deref(),
            Some("/notifications")
        );
        assert_eq!(
            sanitize_notification_route("  /marmot/group-42?unread=1#top  ").as_deref(),
            Some("/marmot/group-42?unread=1#top")
        );
        assert_eq!(sanitize_notification_route("/dms").as_deref(), Some("/dms"));

        for bad in [
            "",
            "   ",
            "notifications",
            "javascript:alert(1)",
            "/javascript:alert(1)",
            "/search?q=JAVASCRIPT:void(0)",
            "data:text/html,<script>alert(1)</script>",
            "/vbscript:msgbox(1)",
            "https://evil.example/phish",
            "http://evil.example/",
            "//evil.example/phish",
            "/\\evil.example/phish",
            "/https://evil.example",
            "/http://evil.example",
            "/protocol-open?uri=nostr:nsec1qqqqqqqqqqqqqq",
            "/NSEC1SECRETKEY",
            "/dms\nSet-Cookie: a=1",
            "/dms\r\n",
            "/dms\x00evil",
            "/dms\u{202e}spoof",
        ] {
            assert_eq!(
                sanitize_notification_route(bad),
                None,
                "expected unsafe notification route to be rejected: {bad:?}"
            );
        }

        let oversized = format!("/{}", "a".repeat(MAX_NOTIFICATION_ROUTE_LEN));
        assert_eq!(sanitize_notification_route(&oversized), None);
    }

    #[test]
    fn pending_notification_route_queue_preserves_fifo_and_drops_unsafe() {
        while take_pending_notification_route().is_some() {}

        push_pending_notification_route("/notifications".to_string());
        push_pending_notification_route("javascript:alert(1)".to_string());
        push_pending_notification_route("https://evil.example".to_string());
        push_pending_notification_route("/dms".to_string());
        push_pending_notification_route("/protocol-open?uri=nsec1secret".to_string());
        push_pending_notification_route("/marmot/abc123".to_string());
        push_pending_notification_route("/dms\nforged".to_string());

        assert_eq!(
            take_pending_notification_route().as_deref(),
            Some("/notifications")
        );
        assert_eq!(take_pending_notification_route().as_deref(), Some("/dms"));
        assert_eq!(
            take_pending_notification_route().as_deref(),
            Some("/marmot/abc123")
        );
        assert_eq!(take_pending_notification_route(), None);

        // Verify race-free Notify wakeup on `wait_for_pending_notification_route()`.
        use std::future::Future;
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut wait_fut = std::pin::pin!(wait_for_pending_notification_route());
        assert_eq!(wait_fut.as_mut().poll(&mut cx), std::task::Poll::Pending);
        push_pending_notification_route("/settings/notifications".to_string());
        assert_eq!(
            wait_fut.as_mut().poll(&mut cx),
            std::task::Poll::Ready("/settings/notifications".to_string())
        );
        assert_eq!(take_pending_notification_route(), None);
    }
}
