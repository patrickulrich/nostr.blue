//! Serbero automated dispute assistant handoff alert banner & transcript drawer.

use crate::components::icons::AlertTriangleIcon;
use crate::routes::Route;
use crate::stores::mostro::solver_dms;
use crate::utils::format::format_relative_time_or;
use dioxus::prelude::*;

/// Flat amber alert banner surfaced at the top of `/mostro/admin/disputes`
/// whenever Serbero hands off a dispute or cannot start automated mediation.
#[component]
pub fn SerberoHandoffBanner() -> Element {
    let nav = navigator();
    let handoffs = solver_dms::unacknowledged_handoffs();
    if handoffs.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "mb-4 rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2.5",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    span { class: "w-2 h-2 rounded-full bg-amber-500 shrink-0" }
                    span { class: "text-xs font-semibold text-amber-800 dark:text-amber-300 uppercase tracking-wider",
                        "Serbero Handoffs ({handoffs.len()})"
                    }
                }
                span { class: "text-[11px] text-muted-foreground",
                    "Automated mediation requested a human solver"
                }
            }
            div { class: "space-y-2",
                for dm in handoffs.into_iter().take(5) {
                    {
                        let event_id = dm.event_id.clone();
                        let dispute_id = dm.dispute_id.clone();
                        let reason = dm.reason();
                        let time_str = format_relative_time_or(dm.created_at.max(0) as u64, "just now");
                        rsx! {
                            div {
                                key: "{event_id}",
                                class: "flex items-center justify-between gap-3 p-2.5 rounded-xl bg-card border border-border text-xs",
                                div { class: "min-w-0",
                                    p { class: "font-medium text-foreground truncate",
                                        "{reason}"
                                    }
                                    p { class: "text-[11px] text-muted-foreground font-mono truncate",
                                        if let Some(ref did) = dispute_id {
                                            "Dispute {did} · {time_str}"
                                        } else {
                                            "{time_str}"
                                        }
                                    }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    if let Some(did) = dispute_id {
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded bg-amber-600 hover:bg-amber-700 text-white font-medium transition cursor-pointer",
                                            onclick: move |_| {
                                                let _ = nav.push(Route::MostroAdminDisputeDetail {
                                                    dispute_id: did.clone(),
                                                });
                                            },
                                            "Open"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 rounded border border-border text-muted-foreground hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| solver_dms::dismiss_handoff(&event_id),
                                        "Dismiss"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Collapsible Serbero briefing transcript drawer for `/mostro/admin/dispute/:dispute_id`.
#[component]
pub fn SerberoTranscriptPanel(dispute_id: String) -> Element {
    // Hoist hook above early return to satisfy Dioxus Rules of Hooks.
    let mut open = use_signal(|| true);
    let dms = solver_dms::dms_for_dispute(&dispute_id);
    if dms.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "rounded-2xl border border-amber-500/30 bg-amber-500/5 p-4 space-y-2",
            button {
                r#type: "button",
                class: "w-full flex items-center justify-between text-left cursor-pointer",
                onclick: move |_| {
                    let cur = *open.read();
                    open.set(!cur);
                },
                span { class: "inline-flex items-center gap-1.5 text-xs font-semibold text-amber-700 dark:text-amber-300 uppercase tracking-wider",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    "Serbero Briefing ({dms.len()})"
                }
                span { class: "text-xs text-muted-foreground",
                    if *open.read() { "Hide" } else { "Show" }
                }
            }
            if *open.read() {
                div { class: "space-y-2 pt-1",
                    for dm in dms {
                        {
                            let ts = format_relative_time_or(dm.created_at.max(0) as u64, "just now");
                            rsx! {
                                div {
                                    key: "{dm.event_id}",
                                    class: "p-3 rounded-xl bg-card border border-border space-y-1 text-xs",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "font-semibold text-foreground", "{dm.subject}" }
                                        span { class: "text-[11px] text-muted-foreground shrink-0", "{ts}" }
                                    }
                                    pre { class: "whitespace-pre-wrap font-sans text-xs text-muted-foreground",
                                        "{dm.text}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
