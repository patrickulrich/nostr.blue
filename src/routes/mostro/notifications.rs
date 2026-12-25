//! Mostro Activity & Notifications page (`/mostro/notifications`).
//!
//! Shows persisted Mostro notifications grouped by day with active-daemon
//! vs all-daemons scope toggle, mark-all-read, and clear controls.

use crate::components::icons::{ArrowsExchangeIcon, BellIcon, CheckCircleIcon};
use crate::components::mostro::notification_row::NotificationRow;
use crate::components::ClientInitializing;
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::routes::Route;
use crate::stores::mostro::notification_store;
use crate::utils::format;
use dioxus::prelude::*;

#[component]
pub fn MostroNotifications() -> Element {
    let mut show_all_daemons = use_signal(|| false);
    let active_daemon_pk = crate::stores::mostro::MOSTRO_NODE_CONFIG
        .read()
        .as_ref()
        .map(|c| c.pubkey.clone())
        .unwrap_or_default();

    let all_notifications: Vec<notification_store::MostroNotification> =
        notification_store::NOTIFICATIONS.read().clone();
    let notifications: Vec<notification_store::MostroNotification> = if *show_all_daemons.read()
        || active_daemon_pk.is_empty()
    {
        all_notifications.clone()
    } else {
        all_notifications
            .iter()
            .filter(|n| {
                n.daemon_pubkey.is_empty()
                    || n.daemon_pubkey.eq_ignore_ascii_case(&active_daemon_pk)
            })
            .cloned()
            .collect()
    };
    let unread = notifications.iter().filter(|n| n.read_at.is_none()).count();

    let mut grouped: Vec<(String, Vec<notification_store::MostroNotification>)> = Vec::new();
    let mut sorted = notifications.clone();
    sorted.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    for n in sorted {
        let label = day_label(n.created_at);
        match grouped.iter_mut().find(|(l, _)| *l == label) {
            Some(entry) => entry.1.push(n),
            None => grouped.push((label, vec![n])),
        }
    }

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            MostroHeader { active_tab: MostroHubTab::Activity }

            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                div { class: "max-w-3xl mx-auto px-4 py-8",
                    ClientInitializing {}
                }
            } else {
                div { class: "max-w-3xl mx-auto px-4 py-5 space-y-4",
                    // Toolbar
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-2",
                            h2 { class: "text-base font-bold text-foreground", "Activity" }
                            if unread > 0 {
                                span { class: "text-xs font-semibold px-2 py-0.5 rounded-full bg-primary/15 text-primary tabular-nums",
                                    "{unread} unread"
                                }
                            }
                        }
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            if !active_daemon_pk.is_empty() {
                                div { class: "inline-flex p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                                    button {
                                        r#type: "button",
                                        class: if !*show_all_daemons.read() {
                                            "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| show_all_daemons.set(false),
                                        "Active Daemon"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if *show_all_daemons.read() {
                                            "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| show_all_daemons.set(true),
                                        "All Daemons"
                                    }
                                }
                            }
                            if !notifications.is_empty() {
                                {
                                    let scope_pk_read = if *show_all_daemons.read() {
                                        None
                                    } else {
                                        Some(active_daemon_pk.clone())
                                    };
                                    let scope_pk_clear = scope_pk_read.clone();
                                    rsx! {
                                        if unread > 0 {
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                                onclick: move |_| {
                                                    notification_store::mark_all_read_for_daemon(
                                                        scope_pk_read.as_deref(),
                                                    );
                                                },
                                                CheckCircleIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                                "Mark all read"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                notification_store::clear_all_for_daemon(
                                                    scope_pk_clear.as_deref(),
                                                );
                                            },
                                            "Clear"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if notifications.is_empty() {
                        div { class: "nb-orb-surface rounded-2xl border border-border p-10 text-center space-y-3",
                            BellIcon { class: "w-10 h-10 text-primary mx-auto".to_string() }
                            h3 { class: "text-base font-bold text-foreground", "No activity yet" }
                            p { class: "text-xs sm:text-sm text-muted-foreground max-w-sm mx-auto",
                                "Trade updates, escrow locks, chat messages, and dispute events will appear here."
                            }
                            Link {
                                to: Route::MostroHome {},
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                "Browse Order Book"
                            }
                        }
                    } else {
                        for (label, group) in grouped {
                            div { key: "{label}", class: "space-y-2",
                                div { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-wider pt-2",
                                    "{label}"
                                }
                                for n in group {
                                    NotificationRow {
                                        key: "{n.id}",
                                        n: n.clone(),
                                        on_click: move |id: String| {
                                            notification_store::mark_read(&id);
                                            if let Some(record) = notification_for_id(&id) {
                                                let is_solver_notif =
                                                    record.action_str == "serbero-handoff"
                                                        || record.action_str.starts_with("admin-");
                                                let has_local_trade = record
                                                    .order_id
                                                    .as_deref()
                                                    .is_some_and(|oid| {
                                                        crate::stores::mostro::find_by_order_id(oid)
                                                            .is_some()
                                                    });
                                                if (is_solver_notif || !has_local_trade)
                                                    && let Some(dispute_id) = record.dispute_id
                                                {
                                                    let _ = navigator().push(
                                                        Route::MostroAdminDisputeDetail { dispute_id },
                                                    );
                                                } else if let Some(order_id) = record.order_id {
                                                    let _ = navigator().push(Route::MostroTradeDetail {
                                                        order_id,
                                                    });
                                                } else if let Some(dispute_id) = record.dispute_id {
                                                    let _ = navigator().push(
                                                        Route::MostroAdminDisputeDetail { dispute_id },
                                                    );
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
        }
    }
}

fn notification_for_id(id: &str) -> Option<notification_store::MostroNotification> {
    notification_store::NOTIFICATIONS
        .read()
        .iter()
        .find(|n| n.id == id)
        .cloned()
}

fn day_label(created_at: i64) -> String {
    let now = crate::platform::timestamp::now_secs() as i64;
    let day_secs = 24 * 60 * 60;
    let today = now / day_secs;
    let that_day = created_at.max(0) / day_secs;
    match today.saturating_sub(that_day) {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        n if n < 7 => format!("{n} days ago"),
        _ => format::format_relative_time(created_at as u64)
            .unwrap_or_else(|| format!("{} days ago", today.saturating_sub(that_day))),
    }
}
