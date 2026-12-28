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
    if let Some(path) = target_path {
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
        let safe_path = target_path
            .filter(|p| p.starts_with('/') && !p.starts_with("//"))
            .map(str::to_string);
        let onclick = wasm_bindgen::closure::Closure::once_into_js(move || {
            if let Some(win) = web_sys::window() {
                let _ = win.focus();
                if let Some(path) = safe_path {
                    let _ = win.location().assign(&path);
                }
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
    let safe_path = target_path
        .filter(|p| p.starts_with('/') && !p.starts_with("//"))
        .map(str::to_string);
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
}
