//! Mostro Activity & Notifications page (`/mostro/notifications`).
//!
//! Aligned with §18A Notifications Hub: `All | Unread` toggle, category chips
//! (`All | Trades | Chat | Disputes | Bonds`), active-daemon vs all-daemons
//! scope, gear link to `/settings/notifications`, confirmed Clear dialog, and
//! windowed rendering via `use_windowed_list_scoped`.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{ArrowsExchangeIcon, BellIcon, CheckCircleIcon, SettingsIcon};
use crate::components::mostro::notification_row::NotificationRow;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::{ClientInitializing, ConfirmModal};
use crate::hooks::{use_windowed_list_scoped, WindowConfig};
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::stores::mostro::notification_store::{self, MostroNotification};
use crate::utils::format;
use dioxus::prelude::*;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivityCategory {
    All,
    Trades,
    Chat,
    Disputes,
    Bonds,
}

fn notification_category(n: &MostroNotification) -> ActivityCategory {
    let a = n.action_str.to_ascii_lowercase();
    if a.contains("chat") {
        ActivityCategory::Chat
    } else if n.dispute_id.is_some()
        || a.contains("dispute")
        || a.starts_with("admin-")
        || a == "serbero-handoff"
    {
        ActivityCategory::Disputes
    } else if a.contains("bond") {
        ActivityCategory::Bonds
    } else {
        ActivityCategory::Trades
    }
}

#[derive(Clone, PartialEq)]
enum ActivityItem {
    Header(String),
    Row(MostroNotification),
}

#[component]
pub fn MostroNotifications() -> Element {
    let nav = navigator();
    let mut show_all_daemons = use_signal(|| false);
    let mut unread_only = use_signal(|| false);
    let mut active_category = use_signal(|| ActivityCategory::All);
    let mut clear_confirm_open = use_signal(|| false);

    use_mostro_back_dismiss(
        *clear_confirm_open.read(),
        EventHandler::new(move |_| clear_confirm_open.set(false)),
    );

    let active_daemon_pk = crate::stores::mostro::MOSTRO_NODE_CONFIG
        .read()
        .as_ref()
        .map(|c| c.pubkey.clone())
        .unwrap_or_default();

    let scoped_notifications = use_memo(move || {
        let active_pk = crate::stores::mostro::MOSTRO_NODE_CONFIG
            .read()
            .as_ref()
            .map(|c| c.pubkey.clone())
            .unwrap_or_default();
        let all_flag = *show_all_daemons.read();
        let mut list: Vec<MostroNotification> = notification_store::NOTIFICATIONS
            .read()
            .iter()
            .filter(|n| {
                all_flag
                    || active_pk.is_empty()
                    || n.daemon_pubkey.is_empty()
                    || n.daemon_pubkey.eq_ignore_ascii_case(&active_pk)
            })
            .cloned()
            .collect();
        list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
        Rc::new(list)
    });

    let scoped = scoped_notifications.read().clone();
    let unread = scoped.iter().filter(|n| n.read_at.is_none()).count();
    let cat_count = |cat: ActivityCategory| -> usize {
        match cat {
            ActivityCategory::All => scoped.len(),
            other => scoped
                .iter()
                .filter(|n| notification_category(n) == other)
                .count(),
        }
    };

    let only_unread = *unread_only.read();
    let sel_cat = *active_category.read();
    let flat_items: Vec<ActivityItem> = {
        let mut out = Vec::new();
        let mut last_day: Option<String> = None;
        for n in scoped.iter() {
            if only_unread && n.read_at.is_some() {
                continue;
            }
            if sel_cat != ActivityCategory::All && notification_category(n) != sel_cat {
                continue;
            }
            let label = day_label(n.created_at);
            if last_day.as_deref() != Some(label.as_str()) {
                last_day = Some(label.clone());
                out.push(ActivityItem::Header(label));
            }
            out.push(ActivityItem::Row(n.clone()));
        }
        out
    };

    let head_key = flat_items.first().map(|item| match item {
        ActivityItem::Header(h) => format!("hdr:{h}"),
        ActivityItem::Row(n) => n.id.clone(),
    });
    let window = use_windowed_list_scoped(
        flat_items.len(),
        head_key,
        Some("mostro-notifications-list".to_string()),
        WindowConfig::COMPACT,
    );

    let on_row_click = use_callback(move |id: String| {
        notification_store::mark_read(&id);
        if let Some(record) = notification_for_id(&id) {
            // `admin-took-dispute`, `admin-settled`, and `admin-canceled` are
            // delivered to regular traders as well as solvers (`H16`). Route to
            // the Solver workbench ONLY for solver-only Serbero handoffs or
            // when the user does not own a local trade for `order_id`.
            let is_solver_only_notif = record.action_str == "serbero-handoff";
            let has_local_trade = record
                .order_id
                .as_deref()
                .is_some_and(|oid| crate::stores::mostro::find_by_order_id(oid).is_some());
            if (is_solver_only_notif || !has_local_trade)
                && let Some(dispute_id) = record.dispute_id
            {
                let _ = nav.push(crate::route_paths::mostro_admin_dispute_detail(&(dispute_id)));
            } else if let Some(order_id) = record.order_id {
                let _ = nav.push(crate::route_paths::mostro_trade_detail(&(order_id)));
            } else if let Some(dispute_id) = record.dispute_id {
                let _ = nav.push(crate::route_paths::mostro_admin_dispute_detail(&(dispute_id)));
            }
        }
    });

    rsx! {
        div { class: "bg-background",
            MostroHeader { active_tab: MostroHubTab::Activity }

            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                div { class: "max-w-3xl mx-auto px-4 py-8",
                    ClientInitializing {}
                }
            } else {
                div { class: "max-w-3xl mx-auto px-4 py-5 space-y-4",
                    // Toolbar: Title + All/Unread + Daemon scope + Mark all read + Clear + Settings gear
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
                            div { class: "inline-flex p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                                button {
                                    r#type: "button",
                                    class: if !only_unread {
                                        "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| unread_only.set(false),
                                    "All"
                                }
                                button {
                                    r#type: "button",
                                    class: if only_unread {
                                        "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| unread_only.set(true),
                                    "Unread"
                                }
                            }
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
                            if !scoped.is_empty() {
                                {
                                    let scope_pk_read = if *show_all_daemons.read() {
                                        None
                                    } else {
                                        Some(active_daemon_pk.clone())
                                    };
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
                                            class: "px-2.5 py-1.5 rounded-xl border border-border bg-card hover:bg-destructive/10 hover:text-destructive hover:border-destructive/30 text-xs font-medium text-muted-foreground transition cursor-pointer",
                                            onclick: move |_| clear_confirm_open.set(true),
                                            "Clear"
                                        }
                                    }
                                }
                            }
                            Link {
                                to: crate::route_paths::settings_notifications(),
                                class: "p-1.5 rounded-xl border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition",
                                title: "Notification settings",
                                "aria-label": "Notification settings",
                                SettingsIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }

                    // Category filter chips
                    if !scoped.is_empty() {
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5",
                            for (cat, label) in [
                                (ActivityCategory::All, "All"),
                                (ActivityCategory::Trades, "Trades"),
                                (ActivityCategory::Chat, "Chat"),
                                (ActivityCategory::Disputes, "Disputes"),
                                (ActivityCategory::Bonds, "Bonds"),
                            ] {
                                {
                                    let cnt = cat_count(cat);
                                    let is_sel = sel_cat == cat;
                                    let cls = if is_sel {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-card border border-border text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition cursor-pointer"
                                    };
                                    rsx! {
                                        button {
                                            key: "{label}",
                                            r#type: "button",
                                            class: "{cls}",
                                            onclick: move |_| active_category.set(cat),
                                            span { "{label}" }
                                            if cnt > 0 {
                                                span { class: "text-[10px] font-bold opacity-80 tabular-nums", "{cnt}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if scoped.is_empty() {
                        div { class: "rounded-2xl border border-border/60 bg-card p-10 text-center space-y-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface mx-auto flex items-center justify-center",
                                BellIcon { class: "w-7 h-7 text-primary".to_string() }
                            }
                            h3 { class: "text-base font-bold text-foreground", "No activity yet" }
                            p { class: "text-xs sm:text-sm text-muted-foreground max-w-sm mx-auto",
                                "Trade updates, escrow locks, chat messages, and dispute events will appear here."
                            }
                            Link {
                                to: crate::route_paths::mostro_home(),
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                "Browse Order Book"
                            }
                        }
                    } else if flat_items.is_empty() {
                        div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-2",
                            p { class: "text-sm font-medium text-foreground", "No matching notifications" }
                            button {
                                r#type: "button",
                                class: "text-xs font-semibold text-primary hover:underline cursor-pointer",
                                onclick: move |_| {
                                    unread_only.set(false);
                                    active_category.set(ActivityCategory::All);
                                },
                                "Show all activity"
                            }
                        }
                    } else {
                        div { id: "mostro-notifications-list", class: "space-y-2",
                            if window.top_spacer_px > 0.0 {
                                div { style: "height: {window.top_spacer_px}px" }
                            }
                            for (offset, item) in flat_items[window.start..window.end].iter().enumerate() {
                                {
                                    let idx = window.start + offset;
                                    match item {
                                        ActivityItem::Header(label) => rsx! {
                                            div {
                                                key: "day-{label}-{idx}",
                                                class: "nb-virtual-item text-[11px] font-semibold text-muted-foreground uppercase tracking-wider pt-2",
                                                "data-virtual-index": "{idx}",
                                                "{label}"
                                            }
                                        },
                                        ActivityItem::Row(n) => rsx! {
                                            div {
                                                key: "{n.id}",
                                                class: "nb-virtual-item",
                                                "data-virtual-index": "{idx}",
                                                NotificationRow {
                                                    n: n.clone(),
                                                    on_click: on_row_click,
                                                }
                                            }
                                        },
                                    }
                                }
                            }
                            if window.bottom_spacer_px > 0.0 {
                                div { style: "height: {window.bottom_spacer_px}px" }
                            }
                        }
                    }
                }
            }

            if *clear_confirm_open.read() {
                {
                    let scope_pk_clear = if *show_all_daemons.read() {
                        None
                    } else {
                        Some(active_daemon_pk.clone())
                    };
                    let scope_label = if scope_pk_clear.is_none() {
                        "across all daemons"
                    } else {
                        "for the active daemon"
                    };
                    rsx! {
                        ConfirmModal {
                            title: "Clear Mostro Activity?".to_string(),
                            message: format!(
                                "This clears your Mostro notification log {scope_label}. Your trades and encrypted chat messages are not affected."
                            ),
                            confirm_text: Some("Clear Activity".to_string()),
                            cancel_text: Some("Cancel".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                clear_confirm_open.set(false);
                                notification_store::clear_all_for_daemon(scope_pk_clear.as_deref());
                            },
                            on_cancel: move |_| clear_confirm_open.set(false),
                        }
                    }
                }
            }
        }
    }
}

fn notification_for_id(id: &str) -> Option<MostroNotification> {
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
