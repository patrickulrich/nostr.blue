//! Reactive Privacy Lock route/surface gate component.
//!
//! Synchronously inspects [`nostrblue_core::stores::privacy_lock::is_scope_locked_tracked`]
//! before rendering `{children}` so deep links and cold starts never flash locked
//! content. When locked, renders [`nostrblue_ui::PrivacyLockBackdrop`] with PIN /
//! passphrase authentication, optional biometric unlock, and anti-brute-force
//! lockout countdown feedback.

use crate::components::icons::{AlertTriangleIcon, EyeIcon, EyeOffIcon, LockIcon, ShieldIcon};
use crate::platform::privacy_lock as platform_lock;
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use nostrblue_core::stores::privacy_lock::{self, LockScope};
use nostrblue_ui::{use_stale_guard, PrivacyLockBackdrop};

/// Guards `children` behind the configured Privacy Lock policy for `scope`.
///
/// - When unlocked (or when Privacy Lock / `scope` is disabled): renders
///   `{children}` directly with zero wrapper markup and zero flash.
/// - When locked: renders an opaque [`PrivacyLockBackdrop`] requiring the user's
///   PIN/passphrase (or biometrics when supported & enabled).
#[component]
pub fn PrivacyLockGate(
    scope: LockScope,
    #[props(default)] label: Option<String>,
    /// Optional cancel/dismiss callback for scoped gates (`Messages`, `Wallet`,
    /// `KeyBackup`) mounted inside modals or sheets. Ignored for `LockScope::App`.
    /// When omitted on a scoped route gate, the lock card offers a "Go Back"
    /// button that navigates back or falls back to Home on cold-entry tabs.
    #[props(default)]
    on_cancel: Option<EventHandler<()>>,
    children: Element,
) -> Element {
    let locked = privacy_lock::is_scope_locked_tracked(scope);
    let config = privacy_lock::PRIVACY_LOCK_CONFIG.read().clone();

    let watch_timeout_secs = if !locked && config.is_scope_enabled(scope) {
        config.inactivity_timeout_secs
    } else {
        0
    };
    let watcher_guard = use_stale_guard();
    use_effect(use_reactive(
        (&watch_timeout_secs, &scope),
        move |(timeout_secs, active_scope)| {
            let stamp = watcher_guard.bump();
            if timeout_secs == 0 {
                return;
            }
            spawn(async move {
                loop {
                    if watcher_guard.is_stale(stamp) {
                        break;
                    }
                    let remaining = privacy_lock::seconds_until_scope_expiry(active_scope);
                    if remaining == 0 {
                        privacy_lock::check_inactivity_expiry();
                        break;
                    }
                    let sleep_secs = remaining.clamp(1, 15);
                    crate::platform::timer::sleep_ms((sleep_secs * 1000) as u32).await;
                    if watcher_guard.is_stale(stamp) {
                        break;
                    }
                    if privacy_lock::check_inactivity_expiry() {
                        break;
                    }
                }
            });
        },
    ));

    if !locked {
        return rsx! { {children} };
    }

    rsx! {
        PrivacyLockOverlayCard { scope, label, on_cancel }
    }
}

#[component]
fn PrivacyLockOverlayCard(
    scope: LockScope,
    label: Option<String>,
    on_cancel: Option<EventHandler<()>>,
) -> Element {
    let is_app_scope = scope == LockScope::App;
    let router_ctx = try_use_context::<dioxus::router::RouterContext>();
    let fallback_nav_cancel = use_callback(move |()| {
        if let Some(router) = router_ctx {
            if router.can_go_back() {
                router.go_back();
            } else {
                let _ = router.replace(nostrblue_core::route_paths::home());
            }
        }
    });
    #[cfg(any(
        feature = "cashu",
        feature = "mostro",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    ))]
    let fallback_funds_modal_cancel = use_callback(move |()| {
        if *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.peek() {
            *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = false;
        }
    });
    let cancel_action: Option<(EventHandler<()>, &'static str)> = if is_app_scope {
        None
    } else if let Some(handler) = on_cancel {
        Some((handler, "Cancel"))
    } else if router_ctx.is_some() {
        Some((fallback_nav_cancel, "Go Back"))
    } else if scope == LockScope::KeyBackup {
        #[cfg(any(
            feature = "cashu",
            feature = "mostro",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        ))]
        {
            Some((fallback_funds_modal_cancel, "Cancel"))
        }
        #[cfg(not(any(
            feature = "cashu",
            feature = "mostro",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        )))]
        {
            None
        }
    } else {
        None
    };
    let config = privacy_lock::PRIVACY_LOCK_CONFIG.read().clone();
    let locked_until = privacy_lock::PRIVACY_LOCK_STATE
        .read()
        .lockout
        .locked_until_unix_secs;

    let mut secret_input = use_signal(ZeroizeString::default);
    let mut show_secret = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut countdown_secs = use_signal(privacy_lock::remaining_lockout_secs);

    let lockout_guard = use_stale_guard();
    use_effect(use_reactive(&locked_until, move |until| {
        let stamp = lockout_guard.bump();
        let initial = until.saturating_sub(crate::platform::timestamp::now_secs());
        countdown_secs.set(initial);
        if initial == 0 {
            return;
        }
        spawn(async move {
            loop {
                crate::platform::timer::sleep_ms(1000).await;
                if lockout_guard.is_stale(stamp) {
                    break;
                }
                let rem = until.saturating_sub(crate::platform::timestamp::now_secs());
                countdown_secs.set(rem);
                if rem == 0 {
                    break;
                }
            }
        });
    }));

    let biometric_ready = config.use_biometrics && platform_lock::is_biometric_available();
    let is_throttled = *countdown_secs.read() > 0;
    let is_busy = *busy.read();
    let can_submit = !is_busy && !is_throttled && !secret_input.read().is_empty();

    let title_text = label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|custom| format!("Unlock {custom}"))
        .unwrap_or_else(|| scope.prompt_title().to_string());
    let subtitle_text = scope.prompt_subtitle();
    let scope_badge = label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| scope.label())
        .to_string();

    let mut submit_secret = move || {
        if *busy.peek() || *countdown_secs.peek() > 0 {
            return;
        }
        let candidate = secret_input.peek().clone();
        if candidate.is_empty() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn(async move {
            let res = privacy_lock::unlock_with_secret_async(scope, candidate).await;
            match res {
                Ok(()) => {
                    secret_input.set(ZeroizeString::default());
                    error.set(None);
                }
                Err(msg) => {
                    secret_input.set(ZeroizeString::default());
                    error.set(Some(msg));
                }
            }
            busy.set(false);
        });
    };

    let trigger_biometrics = move |_| {
        if *busy.peek() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn(async move {
            match privacy_lock::unlock_with_biometrics_async(scope).await {
                Ok(()) => {
                    secret_input.set(ZeroizeString::default());
                    error.set(None);
                }
                Err(msg) => {
                    error.set(Some(msg));
                }
            }
            busy.set(false);
        });
    };

    rsx! {
        PrivacyLockBackdrop {
            aria_label: title_text.clone(),
            blocks_dismissal: is_app_scope,
            on_cancel: cancel_action.map(|(handler, _)| handler),
            div { class: "w-full max-w-md rounded-2xl border border-border bg-card text-card-foreground shadow-xl p-6 space-y-5",
                // Header with lock icon & scope pill
                div { class: "flex flex-col items-center text-center space-y-2.5",
                    div { class: "w-12 h-12 rounded-2xl bg-primary/12 border border-primary/25 text-primary flex items-center justify-center",
                        LockIcon { class: "w-6 h-6".to_string() }
                    }
                    span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full bg-muted border border-border text-[11px] font-semibold text-muted-foreground",
                        "{scope_badge} Protected"
                    }
                    h2 { class: "text-lg font-bold tracking-tight text-foreground",
                        "{title_text}"
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "{subtitle_text}"
                    }
                }

                // Lockout countdown pill when throttled
                if is_throttled {
                    div {
                        class: "flex items-center justify-center gap-2 rounded-xl border border-amber-500/30 bg-amber-500/10 px-3.5 py-2.5 text-xs font-semibold text-amber-700 dark:text-amber-300",
                        role: "status",
                        aria_live: "polite",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Locked out for {*countdown_secs.read()}s after repeated failed attempts" }
                    }
                }

                // Error feedback
                if let Some(ref err_msg) = *error.read() {
                    div {
                        class: "rounded-xl border border-destructive/25 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive",
                        role: "alert",
                        "{err_msg}"
                    }
                }

                // PIN / passphrase input form
                div { class: "space-y-3",
                    div {
                        label { class: "block text-xs font-medium text-foreground mb-1.5",
                            "PIN or Passphrase"
                        }
                        div { class: "relative",
                            input {
                                class: "w-full px-3.5 py-2.5 pr-11 rounded-xl border border-border bg-background text-foreground text-sm focus:outline-hidden focus:ring-2 focus:ring-primary disabled:opacity-50",
                                r#type: if *show_secret.read() { "text" } else { "password" },
                                placeholder: "Enter PIN or passphrase",
                                autocomplete: "current-password",
                                autofocus: true,
                                value: "{secret_input}",
                                disabled: is_busy || is_throttled,
                                oninput: move |evt| secret_input.set(ZeroizeString(evt.value())),
                                onkeydown: move |evt: KeyboardEvent| {
                                    if evt.key() == Key::Enter {
                                        submit_secret();
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                class: "absolute right-3 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground transition-colors cursor-pointer",
                                aria_label: if *show_secret.read() { "Hide PIN or passphrase" } else { "Show PIN or passphrase" },
                                onclick: move |_| {
                                    let next = !*show_secret.peek();
                                    show_secret.set(next);
                                },
                                if *show_secret.read() {
                                    EyeOffIcon { class: "w-4 h-4".to_string() }
                                } else {
                                    EyeIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2.5 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 transition disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer",
                        disabled: !can_submit,
                        onclick: move |_| submit_secret(),
                        if is_busy {
                            "Verifying..."
                        } else if is_throttled {
                            "Try again in {*countdown_secs.read()}s"
                        } else {
                            "Unlock"
                        }
                    }

                    if biometric_ready {
                        button {
                            r#type: "button",
                            class: "w-full inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-xl border border-border bg-muted/50 hover:bg-accent text-foreground font-medium text-sm transition disabled:opacity-50 cursor-pointer",
                            disabled: is_busy,
                            onclick: trigger_biometrics,
                            ShieldIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Unlock with Biometrics" }
                        }
                    }

                    if let Some((cancel_handler, cancel_label)) = cancel_action {
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground font-medium text-xs transition disabled:opacity-50 cursor-pointer",
                            disabled: is_busy,
                            onclick: move |_| cancel_handler.call(()),
                            "{cancel_label}"
                        }
                    }
                }
            }
        }
    }
}
