use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, RefreshIcon, SendIcon, XCircleIcon,
};
use crate::components::{PublishQueueIndicator, SettingsStatusPill, SettingsTone};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::{
    PublishQueueStoreStoreExt, QueueEventStatus, QueueEventType, RelayPublishOutcome,
};
use dioxus::prelude::*;

#[component]
pub fn PublishQueue() -> Element {
    let events = {
        let queue = publish_queue::PUBLISH_QUEUE.resolve();
        queue.events().read().clone()
    };

    let failed: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                e.status,
                QueueEventStatus::Failed { .. }
                    | QueueEventStatus::MaxRetriesExceeded { .. }
                    | QueueEventStatus::PartialFailure
            )
        })
        .collect();
    let pending: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.status, QueueEventStatus::Pending))
        .collect();
    let publishing: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.status, QueueEventStatus::Publishing))
        .collect();
    let success: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                e.status,
                QueueEventStatus::Success | QueueEventStatus::Aborted
            )
        })
        .collect();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] max-w-3xl mx-auto px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                            SendIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Publish Queue"
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if !publishing.is_empty() {
                            SettingsStatusPill {
                                label: format!("{} sending", publishing.len()),
                                tone: SettingsTone::Primary,
                            }
                        }
                        if !pending.is_empty() {
                            SettingsStatusPill {
                                label: format!("{} queued", pending.len()),
                                tone: SettingsTone::Amber,
                            }
                        }
                        if !failed.is_empty() {
                            SettingsStatusPill {
                                label: format!("{} failed", failed.len()),
                                tone: SettingsTone::Destructive,
                            }
                        }
                        if !success.is_empty() && failed.is_empty() && pending.is_empty() && publishing.is_empty() {
                            SettingsStatusPill {
                                label: format!("{} sent", success.len()),
                                tone: SettingsTone::Emerald,
                            }
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
            }

            div { class: "max-w-3xl mx-auto px-4 py-5 space-y-6",
                if !failed.is_empty() || !success.is_empty() {
                    div { class: "flex flex-wrap items-center gap-2",
                        if !failed.is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                                onclick: move |_| {
                                    let _ = spawn(async move {
                                        publish_queue::retry_all_failed().await;
                                    });
                                },
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "Retry All Failed ({failed.len()})"
                            }
                        }
                        if !success.is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-card border border-border text-foreground text-xs font-medium hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    let _ = spawn(async move {
                                        publish_queue::clear_completed().await;
                                    });
                                },
                                "Clear Completed ({success.len()})"
                            }
                        }
                    }
                }

                {render_section("Publishing", SettingsTone::Primary, &publishing)}
                {render_section("Pending", SettingsTone::Amber, &pending)}
                {render_section("Needs Attention", SettingsTone::Destructive, &failed)}
                {render_section("Completed", SettingsTone::Emerald, &success)}

                if events.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-emerald-500 flex items-center justify-center mb-4",
                            CheckCircleIcon { class: "w-6 h-6".to_string() }
                        }
                        h2 { class: "text-base font-semibold text-foreground mb-1",
                            "Publish queue is clear"
                        }
                        p { class: "text-sm text-muted-foreground max-w-sm",
                            "Outgoing events, retries, and partial relay deliveries will be tracked here."
                        }
                    }
                }
            }
        }
    }
}

fn render_section(
    title: &str,
    tone: SettingsTone,
    events: &[&crate::stores::publish_queue::types::QueuedEvent],
) -> Element {
    if events.is_empty() {
        return rsx! {};
    }
    rsx! {
        section { class: "space-y-2.5",
            div { class: "flex items-center justify-between",
                h2 { class: "text-[11px] font-semibold text-muted-foreground uppercase tracking-wider",
                    "{title}"
                }
                SettingsStatusPill {
                    label: format!("{}", events.len()),
                    tone,
                }
            }
            div { class: "space-y-2.5",
                {events.iter().map(|e| {
                    let display_id: String = if e.event_id.chars().count() > 16 {
                        format!("{}…", e.event_id.chars().take(16).collect::<String>())
                    } else {
                        e.event_id.clone()
                    };
                    let id_retry = e.id.clone();
                    let id_abort = e.id.clone();
                    let is_failed = matches!(
                        &e.status,
                        QueueEventStatus::Failed { .. }
                            | QueueEventStatus::MaxRetriesExceeded { .. }
                            | QueueEventStatus::PartialFailure
                    );
                    let total_relays = e.relay_outcomes.len();
                    let accepted_relays = e
                        .relay_outcomes
                        .values()
                        .filter(|o| matches!(o, RelayPublishOutcome::Accepted))
                        .count();
                    let failed_relay_details: Vec<(String, String)> = e
                        .relay_outcomes
                        .iter()
                        .filter_map(|(url, o)| match o {
                            RelayPublishOutcome::Failed(err) => Some((url.clone(), err.clone())),
                            RelayPublishOutcome::Accepted => None,
                        })
                        .collect();
                    rsx! {
                        div {
                            key: "{e.id}",
                            class: "bg-card border border-border/70 rounded-2xl p-4 shadow-xs flex flex-col gap-2.5",
                            div { class: "flex items-start justify-between gap-3",
                                div { class: "flex items-start gap-2.5 flex-1 min-w-0",
                                    div { class: "w-8 h-8 rounded-xl border flex items-center justify-center shrink-0 {tone.icon_box_class()}",
                                        match &e.status {
                                            QueueEventStatus::Publishing => rsx! {
                                                RefreshIcon { class: "w-4 h-4 animate-spin".to_string() }
                                            },
                                            QueueEventStatus::Pending => rsx! {
                                                ClockIcon { class: "w-4 h-4".to_string() }
                                            },
                                            QueueEventStatus::PartialFailure => rsx! {
                                                AlertTriangleIcon { class: "w-4 h-4".to_string() }
                                            },
                                            QueueEventStatus::Failed { .. }
                                            | QueueEventStatus::MaxRetriesExceeded { .. } => rsx! {
                                                XCircleIcon { class: "w-4 h-4".to_string() }
                                            },
                                            QueueEventStatus::Success | QueueEventStatus::Aborted => rsx! {
                                                CheckCircleIcon { class: "w-4 h-4".to_string() }
                                            },
                                        }
                                    }
                                    div { class: "flex-1 min-w-0",
                                        div { class: "flex flex-wrap items-center gap-2",
                                            p { class: "text-sm font-semibold text-foreground truncate",
                                                "{format_event_type(&e.event_type)}"
                                            }
                                            if matches!(e.status, QueueEventStatus::PartialFailure) {
                                                SettingsStatusPill {
                                                    label: format!("Partial ({accepted_relays}/{total_relays})"),
                                                    tone: SettingsTone::Amber,
                                                }
                                            } else if total_relays > 0 {
                                                span { class: "text-xs text-muted-foreground tabular-nums",
                                                    "{accepted_relays}/{total_relays} relays"
                                                }
                                            }
                                            if e.retry_count > 0 {
                                                span { class: "text-xs text-muted-foreground tabular-nums",
                                                    "· retry {e.retry_count}"
                                                }
                                            }
                                        }
                                        p { class: "text-xs font-mono text-muted-foreground mt-0.5 truncate",
                                            "{display_id}"
                                        }
                                    }
                                }
                                if is_failed {
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        {
                                            let id_r = id_retry.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-semibold rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let id = id_r.clone();
                                                        let _ = spawn(async move {
                                                            publish_queue::retry(&id).await;
                                                        });
                                                    },
                                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                                    if matches!(e.status, QueueEventStatus::PartialFailure) {
                                                        "Retry Failed"
                                                    } else {
                                                        "Retry"
                                                    }
                                                }
                                            }
                                        }
                                        {
                                            let id_a = id_abort.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1.5 text-xs font-medium rounded-full border border-border bg-muted/60 text-muted-foreground hover:text-destructive hover:border-destructive/30 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let id = id_a.clone();
                                                        let _ = spawn(async move {
                                                            publish_queue::abort(&id).await;
                                                        });
                                                    },
                                                    "Abort"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !failed_relay_details.is_empty() {
                                ul { class: "text-xs text-muted-foreground border-t border-border/60 pt-2 space-y-1",
                                    for (relay_url, err) in failed_relay_details {
                                        li { key: "{relay_url}", class: "flex items-start gap-1.5 min-w-0",
                                            XCircleIcon { class: "w-3.5 h-3.5 text-destructive shrink-0 mt-0.5".to_string() }
                                            span { class: "font-mono text-foreground/90 shrink-0", "{relay_url}" }
                                            span { class: "truncate", "— {err}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                })}
            }
        }
    }
}

fn format_event_type(t: &QueueEventType) -> String {
    match t {
        QueueEventType::Note => "Note".to_string(),
        QueueEventType::Reaction => "Reaction".to_string(),
        QueueEventType::Repost => "Repost".to_string(),
        QueueEventType::Article => "Article".to_string(),
        QueueEventType::Profile => "Profile".to_string(),
        QueueEventType::Contacts => "Contacts".to_string(),
        QueueEventType::Media => "Media".to_string(),
        QueueEventType::Edit => "Edit".to_string(),
        QueueEventType::DirectMessage => "Direct Message".to_string(),
        QueueEventType::Mostro => "Mostro Sync".to_string(),
        QueueEventType::Calendar => "Calendar Event".to_string(),
        QueueEventType::Shop => "Shop".to_string(),
        QueueEventType::Cashu => "Cashu".to_string(),
        QueueEventType::Bch => "Bitcoin Cash".to_string(),
        QueueEventType::Community => "Community".to_string(),
        QueueEventType::Channel => "Channel".to_string(),
        QueueEventType::Group => "Group".to_string(),
        QueueEventType::PinBoard => "Pin Board".to_string(),
        QueueEventType::Topic => "Topic".to_string(),
        QueueEventType::Pack => "Pack".to_string(),
        QueueEventType::Mute => "Mute/Block".to_string(),
        QueueEventType::Poll => "Poll".to_string(),
        QueueEventType::Bookmark => "Bookmark".to_string(),
        QueueEventType::GitHosting => "Git".to_string(),
        QueueEventType::Nsite => "Static Pages".to_string(),
        QueueEventType::RelayList => "Relay List".to_string(),
        QueueEventType::Workout => "Workout".to_string(),
        QueueEventType::Other(s) => s.clone(),
    }
}
