use crate::components::icons::{AlertTriangleIcon, RefreshIcon};
use crate::components::{
    SettingsSectionCard, SettingsStatusPill, SettingsToggleRow, SettingsTone,
};
use crate::stores::{auth_store, settings_store, sync_store};
use crate::utils::{format_relative_time_or, time::format_relative_time_ex};
use dioxus::prelude::*;
use nostr_sdk::prelude::Timestamp;

#[component]
pub(super) fn NegentropySyncSection() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let settings = settings_store::SETTINGS.read().clone();
    let sync_state = sync_store::SYNC_SERVICE_STATE.read().clone();
    let is_running = matches!(sync_state.phase, sync_store::SyncPhase::Running);
    let (status_text, status_tone) = match sync_state.phase {
        sync_store::SyncPhase::Idle => ("Idle", SettingsTone::Neutral),
        sync_store::SyncPhase::Waiting => ("Waiting", SettingsTone::Amber),
        sync_store::SyncPhase::Running => ("Running", SettingsTone::Primary),
        sync_store::SyncPhase::Succeeded => ("Healthy", SettingsTone::Emerald),
        sync_store::SyncPhase::Failed => ("Failed", SettingsTone::Destructive),
    };
    let next_run = sync_state
        .next_scheduled_at
        .map(|ts| format_relative_time_ex(Timestamp::from(ts), true, true))
        .unwrap_or_else(|| "Not scheduled".to_string());
    let last_success = sync_state
        .last_success_at
        .map(|ts| format_relative_time_or(ts, "just now"))
        .unwrap_or_else(|| "Never".to_string());
    let last_started = sync_state
        .last_started_at
        .map(|ts| format_relative_time_or(ts, "just now"))
        .unwrap_or_else(|| "Never".to_string());

    rsx! {
        SettingsSectionCard {
            title: "Negentropy Background Sync".to_string(),
            description: Some(if auth.is_authenticated {
                "Reconcile your following feed, relay list, identity, and notifications efficiently using NIP-77 set reconciliation on startup, reconnect, and interval.".to_string()
            } else {
                "Sign in to enable background NIP-77 feed and relay reconciliation.".to_string()
            }),
            protocol_tag: Some("NIP-77".to_string()),
            icon: Some(rsx! {
                RefreshIcon {
                    class: if is_running {
                        "w-5 h-5 animate-spin".to_string()
                    } else {
                        "w-5 h-5".to_string()
                    },
                }
            }),
            tone: SettingsTone::Primary,
            header_action: Some(rsx! {
                div { class: "flex items-center gap-2",
                    SettingsStatusPill {
                        label: status_text.to_string(),
                        tone: status_tone,
                    }
                    if auth.is_authenticated {
                        button {
                            r#type: "button",
                            disabled: is_running,
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition disabled:opacity-45 cursor-pointer",
                            onclick: move |_| {
                                crate::services::sync::trigger_manual_sync();
                            },
                            RefreshIcon {
                                class: if is_running {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            if is_running { "Syncing..." } else { "Sync Now" }
                        }
                    }
                }
            }),

            SettingsToggleRow {
                title: "Enable background Negentropy sync".to_string(),
                description: Some("Keep local database caches up to date with minimal bandwidth.".to_string()),
                checked: settings.enable_negentropy_sync,
                disabled: !auth.is_authenticated,
                on_change: move |enabled| {
                    spawn(async move {
                        settings_store::update_negentropy_sync_enabled(enabled).await;
                    });
                },
            }

            div { class: "flex items-center justify-between gap-3 flex-wrap p-3.5 rounded-xl bg-muted/35 border border-border/60",
                div {
                    div { class: "text-sm font-medium text-foreground", "Sync Interval" }
                    p { class: "text-xs text-muted-foreground", "Minutes between scheduled reconciliation passes (1–1440)." }
                }
                div { class: "flex items-center gap-2",
                    input {
                        class: "w-24 rounded-xl border border-border bg-background px-3 py-1.5 text-sm text-foreground tabular-nums focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        r#type: "number",
                        min: "1",
                        max: "1440",
                        value: "{settings.negentropy_sync_interval_minutes}",
                        disabled: !auth.is_authenticated,
                        onchange: move |evt| {
                            if let Ok(interval) = evt.value().parse::<u32>() {
                                spawn(async move {
                                    settings_store::update_negentropy_sync_interval_minutes(interval).await;
                                });
                            }
                        },
                    }
                    span { class: "text-xs text-muted-foreground", "min" }
                }
            }

            div { class: "grid gap-3 md:grid-cols-2",
                div { class: "rounded-xl bg-muted/35 border border-border/60 p-3.5 space-y-1.5",
                    div { class: "flex items-center justify-between text-xs",
                        span { class: "font-semibold text-foreground", "Current Status" }
                        span { class: "text-muted-foreground", "{status_text}" }
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        {sync_state.waiting_reason.clone().unwrap_or_else(|| "No sync has run yet".to_string())}
                    }
                    if let Some(target) = sync_state.active_target {
                        p { class: "text-[11px] text-muted-foreground",
                            "Active target: "
                            {
                                match target {
                                    sync_store::SyncTarget::FollowingFeed => "Following feed",
                                    sync_store::SyncTarget::RelayList => "Relay list",
                                    sync_store::SyncTarget::OwnIdentity => "Own identity",
                                    sync_store::SyncTarget::OwnContent => "Own content",
                                    sync_store::SyncTarget::FollowedProfiles => "Followed profiles",
                                    sync_store::SyncTarget::Notifications => "Notifications",
                                }
                            }
                        }
                    }
                    if let Some(progress) = sync_state.progress {
                        p { class: "text-[11px] text-muted-foreground tabular-nums",
                            "Progress: {progress.current}/{progress.total}"
                        }
                    }
                }
                div { class: "rounded-xl bg-muted/35 border border-border/60 p-3.5 space-y-1.5 text-xs",
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Last success" }
                        span { class: "font-medium text-foreground tabular-nums", "{last_success}" }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Last start" }
                        span { class: "font-medium text-foreground tabular-nums", "{last_started}" }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Next run" }
                        span { class: "font-medium text-foreground tabular-nums", "{next_run}" }
                    }
                }
            }

            if let Some(error) = sync_state.last_error.as_ref() {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "Last error: {error}" }
                }
            }

            div { class: "grid gap-3 sm:grid-cols-2",
                div { class: "rounded-xl border border-border/60 bg-background p-3.5 space-y-1",
                    div { class: "flex items-center justify-between text-xs",
                        h4 { class: "font-semibold text-foreground", "Following Feed" }
                        span { class: "text-muted-foreground tabular-nums",
                            {
                                sync_state.following_feed.last_success_at
                                    .map(|ts| format_relative_time_or(ts, "just now"))
                                    .unwrap_or_else(|| "Never".to_string())
                            }
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground tabular-nums",
                        "Received {sync_state.following_feed.received_count} · Local {sync_state.following_feed.local_count} · Remote {sync_state.following_feed.remote_count} · Sent {sync_state.following_feed.sent_count}"
                    }
                }
                div { class: "rounded-xl border border-border/60 bg-background p-3.5 space-y-1",
                    div { class: "flex items-center justify-between text-xs",
                        h4 { class: "font-semibold text-foreground", "Relay List" }
                        span { class: "text-muted-foreground tabular-nums",
                            {
                                sync_state.relay_list.last_success_at
                                    .map(|ts| format_relative_time_or(ts, "just now"))
                                    .unwrap_or_else(|| "Never".to_string())
                            }
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground tabular-nums",
                        "Received {sync_state.relay_list.received_count} · Local {sync_state.relay_list.local_count} · Remote {sync_state.relay_list.remote_count} · Sent {sync_state.relay_list.sent_count}"
                    }
                }
            }
        }
    }
}
