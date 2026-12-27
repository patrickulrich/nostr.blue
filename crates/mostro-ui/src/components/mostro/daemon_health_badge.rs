//! Compact live kind-38389 Mostro daemon health indicator & subsystem details.

use crate::components::icons::XIcon;
use crate::components::PopoverBackdrop;
use crate::stores::mostro::health_store;
use dioxus::prelude::*;
use nostrblue_mostro::health::{CheckState, DaemonHealth, HealthStatus};

/// Compact green/amber/red health pill with optional click-to-expand subsystem popover.
#[component]
pub fn DaemonHealthBadge(
    daemon_pubkey: String,
    #[props(default = false)]
    expandable: bool,
) -> Element {
    let mut expanded = use_signal(|| false);
    let health_opt = health_store::get_health(&daemon_pubkey);
    let Some(health) = health_opt else {
        return rsx! {};
    };
    let now = crate::platform::timestamp::now_secs() as i64;
    let expired = health.is_expired(now);

    let (dot_cls, pill_cls, label) = if expired {
        (
            "bg-muted-foreground/60",
            "bg-muted text-muted-foreground border-border",
            "Health Stale",
        )
    } else if health.maintenance_mode {
        (
            "bg-amber-500",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30",
            "Maintenance",
        )
    } else {
        match health.status {
            HealthStatus::Ok => (
                "bg-emerald-500",
                "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30",
                "Healthy",
            ),
            HealthStatus::Degraded => (
                "bg-amber-500",
                "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30",
                "Degraded",
            ),
            HealthStatus::Down => (
                "bg-red-500",
                "bg-red-500/15 text-red-700 dark:text-red-300 border-red-500/30",
                "Down",
            ),
        }
    };

    let height_suffix = health
        .lnd_block_height
        .map(|h| format!(" · #{h}"))
        .unwrap_or_default();

    rsx! {
        div { class: "relative inline-block",
            if expandable {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-2 py-0.5 text-[11px] font-medium rounded-full border {pill_cls} hover:opacity-90 transition",
                    title: "Click to inspect daemon subsystem health (kind 38389)",
                    onclick: move |_| {
                        let next = !*expanded.read();
                        expanded.set(next);
                    },
                    span { class: "w-1.5 h-1.5 rounded-full {dot_cls}" }
                    "{label}{height_suffix}"
                }
            } else {
                span {
                    class: "inline-flex items-center gap-1.5 px-2 py-0.5 text-[11px] font-medium rounded-full border {pill_cls}",
                    title: "Daemon health (kind 38389)",
                    span { class: "w-1.5 h-1.5 rounded-full {dot_cls}" }
                    "{label}"
                }
            }

            if expandable && *expanded.read() {
                PopoverBackdrop {
                    on_close: move |_| expanded.set(false),
                }
                div { class: "absolute left-0 sm:right-0 sm:left-auto z-50 mt-2 w-72 p-3.5 rounded-2xl bg-popover text-popover-foreground border border-border shadow-xl space-y-2 text-xs",
                    div { class: "flex items-center justify-between",
                        span { class: "font-semibold text-foreground", "Daemon Health Telemetry" }
                        button {
                            r#type: "button",
                            class: "p-1 rounded-md text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            aria_label: "Close health details",
                            onclick: move |_| expanded.set(false),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                    DaemonHealthDetails { health: health.clone() }
                }
            }
        }
    }
}

/// Full subsystem check breakdown for settings or health popovers.
#[component]
pub fn DaemonHealthDetails(health: DaemonHealth) -> Element {
    let now = crate::platform::timestamp::now_secs() as i64;
    let expired = health.is_expired(now);
    rsx! {
        div { class: "space-y-1.5 text-xs",
            if expired {
                p { class: "text-amber-600 dark:text-amber-400 font-medium",
                    "Last health heartbeat has expired (daemon may be offline or relays disconnected)."
                }
            }
            if !health.checks.is_empty() {
                div { class: "space-y-1",
                    for chk in &health.checks {
                        {
                            let state_cls = match chk.state {
                                CheckState::Ok => "text-emerald-600 dark:text-emerald-400",
                                CheckState::Warn => "text-amber-600 dark:text-amber-400 font-medium",
                                CheckState::Fail => "text-red-600 dark:text-red-400 font-semibold",
                                CheckState::Unknown => "text-muted-foreground",
                            };
                            rsx! {
                                div {
                                    key: "{chk.name}",
                                    class: "flex items-center justify-between gap-2",
                                    span { class: "text-muted-foreground", "{chk.display_name()}" }
                                    span { class: "{state_cls}", "{chk.state.label()}" }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(height) = health.lnd_block_height {
                div { class: "flex items-center justify-between pt-1 border-t border-border/60 text-[11px]",
                    span { class: "text-muted-foreground", "LND Block Height" }
                    span { class: "font-mono tabular-nums",
                        "#{height}"
                        if health.lnd_synced_to_chain == Some(false) {
                            " (syncing)"
                        }
                    }
                }
            }
            if health.seq > 0 {
                div { class: "flex items-center justify-between text-[11px] text-muted-foreground",
                    span { "Heartbeat seq" }
                    span { class: "font-mono", "#{health.seq}" }
                }
            }
        }
    }
}
