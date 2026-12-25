use crate::stores::relay::auth_coordinator::{
    self, PendingAuthRequest, RelayAuthDecision,
};
use dioxus::prelude::*;

/// Non-blocking banner shown when a non-configured relay requests NIP-42 AUTH.
///
/// Mounted once in `Layout`. Enables interactive Tier 3 prompting while mounted
/// and disables it on drop.
#[component]
pub fn RelayAuthBanner() -> Element {
    let mut pending = use_signal(auth_coordinator::pending_requests);

    use_hook(|| {
        auth_coordinator::set_interactive_mode(true);
    });
    use_drop(|| {
        auth_coordinator::set_interactive_mode(false);
    });

    use_future(move || async move {
        let mut rx = auth_coordinator::subscribe_pending();
        pending.set(rx.borrow_and_update().clone());
        while rx.changed().await.is_ok() {
            pending.set(rx.borrow_and_update().clone());
        }
    });

    let queue: Vec<PendingAuthRequest> = pending.read().clone();
    let Some(first) = queue.first() else {
        return rsx! {};
    };
    let remaining = queue.len().saturating_sub(1);
    let relay_key_once = first.relay_key.clone();
    let relay_key_always = first.relay_key.clone();
    let relay_key_never = first.relay_key.clone();
    let relay_key_dismiss = first.relay_key.clone();
    let display_url = first.relay_url.clone();
    let purpose_label = first.purpose.label();
    let challenge_count = first.challenge_count;
    let timed_out = first.timed_out;

    rsx! {
        div {
            role: "status",
            aria_live: "polite",
            class: "lg:sticky lg:top-0 z-40 border-b border-amber-500/40 bg-background/95 shadow-md lg:shadow-none backdrop-blur-md text-sm",
            div { class: "bg-amber-500/12 px-4 py-2.5 flex flex-wrap items-center justify-between gap-2",
                div { class: "min-w-0 flex-1",
                    p { class: "font-medium text-foreground truncate",
                        "Relay requests authentication (NIP-42)"
                        span { class: "ml-2 inline-flex items-center rounded-full bg-muted px-2 py-0.5 text-xs font-medium text-muted-foreground",
                            "Connected for: {purpose_label}"
                        }
                        if remaining > 0 {
                            span { class: "ml-2 inline-flex items-center rounded-full bg-amber-500/20 px-2 py-0.5 text-xs font-semibold text-amber-700 dark:text-amber-300",
                                "+{remaining} more"
                            }
                        }
                    }
                    p { class: "text-xs text-muted-foreground break-all",
                        "{display_url}"
                        if challenge_count > 1 {
                            " ({challenge_count} requests)"
                        }
                        if timed_out {
                            " — timed out; approving will reconnect"
                        } else {
                            " — shares your public key with this relay"
                        }
                    }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 rounded-md bg-primary text-primary-foreground text-xs font-medium hover:opacity-90 transition",
                        onclick: move |_| {
                            auth_coordinator::resolve_auth_request(
                                &relay_key_once,
                                RelayAuthDecision::AllowOnce,
                            );
                        },
                        "Allow Once"
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 rounded-md bg-emerald-600 text-white text-xs font-medium hover:bg-emerald-700 transition",
                        onclick: move |_| {
                            auth_coordinator::resolve_auth_request(
                                &relay_key_always,
                                RelayAuthDecision::AllowAlways,
                            );
                        },
                        "Always"
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 rounded-md bg-destructive text-destructive-foreground text-xs font-medium hover:opacity-90 transition",
                        onclick: move |_| {
                            auth_coordinator::resolve_auth_request(
                                &relay_key_never,
                                RelayAuthDecision::DenyAlways,
                            );
                        },
                        "Never"
                    }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss relay authentication request",
                        class: "p-1 rounded-md text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| {
                            auth_coordinator::resolve_auth_request(
                                &relay_key_dismiss,
                                RelayAuthDecision::DenyOnce,
                            );
                        },
                        crate::components::icons::XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}
