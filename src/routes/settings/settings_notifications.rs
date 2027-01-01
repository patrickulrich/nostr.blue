//! Dedicated Notifications & Alerts Settings Page (`/settings/notifications`).
//!
//! Covers:
//! - Feed display defaults (audience scope, opt-in split Following/Everyone tabs,
//!   unified activity bundling, show/hide reactions in All, anti-spam diversion)
//! - Encrypted NIP-78 read-state synchronization (`UserPrefsBlob`)
//! - Device-local OS / Browser / Desktop alert master switch, permission status,
//!   and "Send Test Alert" button
//! - Per-category OS alert toggles + minimum zap sats threshold + zap WoT exemption
//! - Quiet Hours / Do Not Disturb (local clock start–end) & lock-screen redaction
//! - `#[cfg(feature = "mobile_platform")]` Android foreground relay service toggle

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{
    BellIcon, BoltIcon, ClockIcon, LockIcon, MessageCircleIcon, ShieldIcon,
};
use crate::components::{
    SegmentedChoice, SettingsNavRow, SettingsSectionCard, SettingsSegmentedRow, SettingsStatusPill,
    SettingsToggleRow, SettingsTone,
};
use crate::routes::Route;
use crate::platform::os_notify::{self, NotificationPermissionState, NotifyKind};
use crate::services::push_notifications::{self, PUSH_RUNTIME_STATUS, PushTransportKind};
use crate::stores::ui::settings_store::{self, NotificationAudience, SETTINGS};
use crate::stores::auth_store;
use dioxus::prelude::*;

fn audience_to_value(aud: NotificationAudience) -> &'static str {
    match aud {
        NotificationAudience::Everyone => "everyone",
        NotificationAudience::Wot => "wot",
        NotificationAudience::Following => "following",
    }
}

fn audience_from_value(val: &str) -> NotificationAudience {
    match val {
        "wot" => NotificationAudience::Wot,
        "following" => NotificationAudience::Following,
        _ => NotificationAudience::Everyone,
    }
}

fn format_hour_label(hour: u8) -> String {
    let h = hour % 24;
    match h {
        0 => "12:00 AM".to_string(),
        1..=11 => format!("{h}:00 AM"),
        12 => "12:00 PM".to_string(),
        _ => format!("{}:00 PM", h - 12),
    }
}

#[component]
pub fn SettingsNotifications() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let settings = SETTINGS.read().clone();
    let prefs = settings.notifications.clone();
    let push_prefs = settings.push.clone();
    let push_status = PUSH_RUNTIME_STATUS.read().clone();

    let mut device_os_alerts = use_signal(settings_store::load_device_os_alerts_enabled);
    let mut perm_state = use_signal(os_notify::permission_state);
    let mut test_sent = use_signal(|| false);
    let mut device_endpoint_input = use_signal(|| {
        push_notifications::load_device_push_endpoint().unwrap_or_default()
    });
    let mut device_token_input = use_signal(|| {
        push_notifications::load_device_push_token().unwrap_or_default()
    });
    let mut mip05_validation_status: Signal<Option<Result<String, String>>> = use_signal(|| None);
    let mut mip05_validating = use_signal(|| false);
    let mut device_endpoint_error = use_signal(|| Option::<String>::None);

    #[cfg(feature = "mobile_platform")]
    let mut android_bg_relay = use_signal(settings_store::load_android_bg_relay_enabled);

    let (perm_label, perm_tone) = match *perm_state.read() {
        NotificationPermissionState::Granted => ("Granted", SettingsTone::Emerald),
        NotificationPermissionState::Default => ("Not asked", SettingsTone::Amber),
        NotificationPermissionState::Denied => ("Blocked by browser/OS", SettingsTone::Destructive),
        NotificationPermissionState::Unsupported => ("Unsupported", SettingsTone::Neutral),
    };

    let os_on = *device_os_alerts.read();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Notifications,
            page_title: "Notifications & Alerts".to_string(),
            page_subtitle: Some("Feed filtering, OS alerts, quiet hours, and encrypted read sync".to_string()),

            // 1. Feed Display & Filtering
            SettingsSectionCard {
                title: "Notification Feed".to_string(),
                description: Some("Control default audience filtering, burst bundling, and spam screening on /notifications.".to_string()),
                protocol_tag: Some("Synced · NIP-78".to_string()),
                icon: Some(rsx! { BellIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Primary,

                SettingsSegmentedRow {
                    title: "Default Audience Scope".to_string(),
                    description: Some("Which notifications appear first when opening /notifications.".to_string()),
                    options: vec![
                        SegmentedChoice::new("everyone", "All"),
                        SegmentedChoice::new("wot", "Web of Trust"),
                        SegmentedChoice::new("following", "Following"),
                    ],
                    selected: audience_to_value(prefs.default_audience).to_string(),
                    on_select: move |val: String| {
                        let next = audience_from_value(&val);
                        spawn(async move {
                            settings_store::update_notification_prefs(|n| {
                                n.default_audience = next;
                            })
                            .await;
                        });
                    },
                }

                div { class: "space-y-2.5 pt-2",
                    SettingsToggleRow {
                        title: "Split Following & Everyone tabs".to_string(),
                        description: Some("Use classic top underline tabs separating Following from Everyone instead of compact audience pills.".to_string()),
                        checked: prefs.split_following_everyone,
                        on_change: move |checked| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| {
                                    n.split_following_everyone = checked;
                                })
                                .await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Bundle activity bursts per post".to_string(),
                        description: Some("Combine reactions, reposts, and zaps targeting the same post on the same day into one compact card.".to_string()),
                        checked: prefs.group_activity_bursts,
                        on_change: move |checked| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| {
                                    n.group_activity_bursts = checked;
                                })
                                .await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Show reactions in All feed".to_string(),
                        description: Some("Turn off to keep the main feed focused on replies, mentions, reposts, and zaps (reactions stay accessible under the Reactions filter).".to_string()),
                        checked: prefs.show_reactions_in_feed,
                        on_change: move |checked| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| {
                                    n.show_reactions_in_feed = checked;
                                })
                                .await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Screen untrusted spam into collapsible drawer".to_string(),
                        description: Some("Divert hashtag-stuffed, mention-sprayed, and duplicate copy-paste events from untrusted accounts without silently deleting them.".to_string()),
                        checked: prefs.filter_untrusted_spam,
                        on_change: move |checked| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| {
                                    n.filter_untrusted_spam = checked;
                                })
                                .await;
                            });
                        },
                    }
                }
            }

            // 2. Encrypted Read-State Sync
            SettingsSectionCard {
                title: "Cross-Device Read Sync".to_string(),
                description: Some("Sync when you last checked notifications privately across devices inside your NIP-44 encrypted preferences blob (never published in plaintext).".to_string()),
                protocol_tag: Some("NIP-44 · Kind 30078".to_string()),
                icon: Some(rsx! { LockIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Emerald,

                SettingsToggleRow {
                    title: "Sync read state across devices".to_string(),
                    description: Some(if auth.is_authenticated {
                        "Your read watermark is encrypted to your own key before being sent to your relays.".to_string()
                    } else {
                        "Sign in to sync notification read status across devices.".to_string()
                    }),
                    checked: settings.sync_notifications,
                    disabled: !auth.is_authenticated,
                    on_change: move |enabled| {
                        spawn(async move {
                            settings_store::update_notification_sync(enabled).await;
                        });
                    },
                }
            }

            // 3. Device OS / Browser Alerts
            SettingsSectionCard {
                title: "Device OS & Browser Alerts".to_string(),
                description: Some("Alert settings below are stored on this device only, while per-category filters sync across devices.".to_string()),
                protocol_tag: Some("On-device".to_string()),
                icon: Some(rsx! { BellIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Primary,
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: perm_label.to_string(),
                        tone: perm_tone,
                    }
                }),

                SettingsToggleRow {
                    title: "Enable alerts on this device".to_string(),
                    description: Some("Show native browser, desktop, or Android notifications when the app is in the background.".to_string()),
                    checked: os_on,
                    on_change: move |enabled| {
                        if enabled {
                            os_notify::request_permission();
                        }
                        settings_store::set_device_os_alerts_enabled(enabled);
                        device_os_alerts.set(enabled);
                        perm_state.set(os_notify::permission_state());
                    },
                }

                div { class: "flex items-center gap-2 flex-wrap",
                    if *perm_state.read() == NotificationPermissionState::Default {
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                os_notify::request_permission();
                                settings_store::set_device_os_alerts_enabled(true);
                                device_os_alerts.set(true);
                                perm_state.set(os_notify::permission_state());
                            },
                            "Request Permission"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            os_notify::send(
                                NotifyKind::General,
                                "nostr.blue Test Alert",
                                "Device notifications are working on this device.",
                                Some("/settings/notifications"),
                                true,
                            );
                            test_sent.set(true);
                            spawn(async move {
                                crate::platform::timer::sleep_ms(3000).await;
                                test_sent.set(false);
                            });
                        },
                        if *test_sent.read() {
                            "Test Alert Sent"
                        } else {
                            "Send Test Alert"
                        }
                    }
                }

                // Android Background Foreground Relay Service (no GMS — FOSS & Play Store parity)
                {
                    #[cfg(feature = "mobile_platform")]
                    {
                        rsx! {
                            div { class: "pt-3 border-t border-border/60",
                                SettingsToggleRow {
                                    title: "Background Relay Notification Service".to_string(),
                                    description: Some("Keep a lightweight foreground relay listener running on Android so replies, DMs, and zaps arrive without Google Play Services or third-party push servers.".to_string()),
                                    badge: Some("Android · Local".to_string()),
                                    checked: *android_bg_relay.read(),
                                    on_change: move |enabled| {
                                        settings_store::set_android_bg_relay_enabled(enabled);
                                        android_bg_relay.set(enabled);
                                    },
                                }
                            }
                        }
                    }
                    #[cfg(not(feature = "mobile_platform"))]
                    {
                        rsx! {}
                    }
                }
            }

            // 4. Per-Category OS Alert Rules & Zap Threshold
            SettingsSectionCard {
                title: "Alert Categories & Audience".to_string(),
                description: Some("Choose which events trigger OS notifications and who is allowed to alert you.".to_string()),
                icon: Some(rsx! { BoltIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Amber,

                SettingsSegmentedRow {
                    title: "Who can trigger OS alerts".to_string(),
                    description: Some("Limit background notifications to your Web of Trust or direct follows.".to_string()),
                    options: vec![
                        SegmentedChoice::new("everyone", "Everyone"),
                        SegmentedChoice::new("wot", "Web of Trust"),
                        SegmentedChoice::new("following", "Following"),
                    ],
                    selected: audience_to_value(prefs.alert_audience).to_string(),
                    on_select: move |val: String| {
                        let next = audience_from_value(&val);
                        spawn(async move {
                            settings_store::update_notification_prefs(|n| {
                                n.alert_audience = next;
                            })
                            .await;
                        });
                    },
                }

                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-2",
                    SettingsToggleRow {
                        title: "Replies & Comments".to_string(),
                        checked: prefs.alert_replies,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_replies = v).await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Mentions & Badges".to_string(),
                        checked: prefs.alert_mentions,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_mentions = v).await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Zaps & Nutzaps".to_string(),
                        checked: prefs.alert_zaps,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_zaps = v).await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Direct Messages & Groups".to_string(),
                        checked: prefs.alert_dms,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_dms = v).await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Calendar Invites & Reminders".to_string(),
                        checked: prefs.alert_calendar,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_calendar = v).await;
                            });
                        },
                    }
                    {
                        #[cfg(feature = "mostro")]
                        {
                            rsx! {
                                SettingsToggleRow {
                                    title: "P2P Trade Updates".to_string(),
                                    checked: prefs.alert_trades,
                                    on_change: move |v| {
                                        spawn(async move {
                                            settings_store::update_notification_prefs(|n| n.alert_trades = v).await;
                                        });
                                    },
                                }
                            }
                        }
                        #[cfg(not(feature = "mostro"))]
                        {
                            rsx! {}
                        }
                    }
                    SettingsToggleRow {
                        title: "Reactions".to_string(),
                        checked: prefs.alert_reactions,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_reactions = v).await;
                            });
                        },
                    }
                    SettingsToggleRow {
                        title: "Reposts".to_string(),
                        checked: prefs.alert_reposts,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_reposts = v).await;
                            });
                        },
                    }
                }

                // Minimum Zap sats alert threshold & Zap audience exemption
                div { class: "pt-3 border-t border-border/60 space-y-3",
                    div { class: "flex items-center justify-between gap-3 flex-wrap",
                        div {
                            div { class: "text-sm font-medium text-foreground",
                                "Minimum Zap Amount for Alerts"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Ignore tiny zap dust below this threshold when triggering OS alerts (0 = alert on all zaps)."
                            }
                        }
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "number",
                                min: "0",
                                max: "10000000",
                                class: "w-28 px-3 py-1.5 rounded-xl border border-border bg-background text-sm text-foreground tabular-nums focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{prefs.min_zap_sats_alert}",
                                onchange: move |evt| {
                                    if let Ok(val) = evt.value().parse::<u64>() {
                                        spawn(async move {
                                            settings_store::update_notification_prefs(|n| {
                                                n.min_zap_sats_alert = val;
                                            })
                                            .await;
                                        });
                                    }
                                },
                            }
                            span { class: "text-xs text-muted-foreground", "sats" }
                        }
                    }

                    SettingsToggleRow {
                        title: "Always alert on zaps outside audience filter".to_string(),
                        description: Some("Allow zaps above your minimum sats threshold to notify you even when alert audience is set to WoT or Following.".to_string()),
                        checked: prefs.alert_zap_exempt,
                        on_change: move |v| {
                            spawn(async move {
                                settings_store::update_notification_prefs(|n| n.alert_zap_exempt = v).await;
                            });
                        },
                    }
                }
            }

            // 5. Quiet Hours (DND) & Lock-Screen Privacy
            SettingsSectionCard {
                title: "Quiet Hours & Lock-Screen Privacy".to_string(),
                description: Some("Pause OS alerts overnight using your local clock and hide sensitive message previews on lock screens.".to_string()),
                icon: Some(rsx! { ClockIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Violet,

                SettingsToggleRow {
                    title: "Enable Quiet Hours (Do Not Disturb)".to_string(),
                    description: Some("Suppress non-urgent OS notifications during your scheduled window.".to_string()),
                    checked: prefs.quiet_hours_enabled,
                    on_change: move |v| {
                        spawn(async move {
                            settings_store::update_notification_prefs(|n| n.quiet_hours_enabled = v).await;
                        });
                    },
                }

                if prefs.quiet_hours_enabled {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 p-3.5 rounded-xl bg-muted/35 border border-border/60",
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground block",
                                "Start time (local)"
                            }
                            select {
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{prefs.quiet_hours_start}",
                                onchange: move |evt| {
                                    if let Ok(h) = evt.value().parse::<u8>() {
                                        spawn(async move {
                                            settings_store::update_notification_prefs(|n| {
                                                n.quiet_hours_start = h % 24;
                                            })
                                            .await;
                                        });
                                    }
                                },
                                for h in 0..24u8 {
                                    option {
                                        key: "start-{h}",
                                        value: "{h}",
                                        selected: prefs.quiet_hours_start == h,
                                        "{format_hour_label(h)}"
                                    }
                                }
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground block",
                                "End time (local)"
                            }
                            select {
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{prefs.quiet_hours_end}",
                                onchange: move |evt| {
                                    if let Ok(h) = evt.value().parse::<u8>() {
                                        spawn(async move {
                                            settings_store::update_notification_prefs(|n| {
                                                n.quiet_hours_end = h % 24;
                                            })
                                            .await;
                                        });
                                    }
                                },
                                for h in 0..24u8 {
                                    option {
                                        key: "end-{h}",
                                        value: "{h}",
                                        selected: prefs.quiet_hours_end == h,
                                        "{format_hour_label(h)}"
                                    }
                                }
                            }
                        }
                    }
                }

                SettingsToggleRow {
                    title: "Hide message & author previews on lock screen".to_string(),
                    description: Some("Show generic banners such as \"New direct message\" or \"New reply\" instead of sender names and text excerpts.".to_string()),
                    badge: Some("Privacy".to_string()),
                    checked: prefs.hide_os_previews,
                    on_change: move |v| {
                        spawn(async move {
                            settings_store::update_notification_prefs(|n| n.hide_os_previews = v).await;
                        });
                    },
                }

                div { class: "flex items-center gap-2 text-xs text-muted-foreground pt-1",
                    ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                    span { "Blocked users, muted posts, and hidden words are always suppressed before OS alert dispatch." }
                }
            }

            // 6. Push Notifications (NIP-XX · Push Relay · Marmot MIP-05)
            SettingsSectionCard {
                title: "Push Notifications (NIP-XX · Push Relay · Marmot MIP-05)".to_string(),
                description: Some("Configure encrypted push servers for background wakeups across NIP-XX (3079/3080/3083), HTTP Push Relays (22242), and post-quantum Marmot MIP-05 (marmot-push-v2). Disabled until configured.".to_string()),
                protocol_tag: Some("Encrypted · Opt-in".to_string()),
                icon: Some(rsx! { BellIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Emerald,
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: PushTransportKind::current().label().to_string(),
                        tone: if push_prefs.enabled { SettingsTone::Emerald } else { SettingsTone::Neutral },
                    }
                }),

                SettingsToggleRow {
                    title: "Enable Push Notification Registration".to_string(),
                    description: Some(PushTransportKind::current().description().to_string()),
                    checked: push_prefs.enabled,
                    disabled: !auth.is_authenticated,
                    on_change: move |enabled| {
                        spawn(async move {
                            settings_store::update_push_preferences(|p| {
                                p.enabled = enabled;
                            })
                            .await;
                        });
                    },
                }

                // Device endpoint / token (stored device-locally)
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 p-3.5 rounded-xl bg-muted/35 border border-border/60",
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-muted-foreground block",
                            "Device Push Endpoint (https://, ?up=1 auto-stripped)"
                        }
                        input {
                            r#type: "url",
                            placeholder: "https://ntfy.example.org/up-endpoint",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{device_endpoint_input}",
                            oninput: move |evt| {
                                device_endpoint_input.set(evt.value());
                                device_endpoint_error.set(None);
                            },
                            onchange: move |evt| {
                                let raw = evt.value();
                                match push_notifications::save_device_push_endpoint(Some(&raw)) {
                                    Ok(saved) => {
                                        device_endpoint_input.set(saved.unwrap_or_default());
                                        device_endpoint_error.set(None);
                                    }
                                    Err(err) => {
                                        device_endpoint_error.set(Some(err));
                                    }
                                }
                            },
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-muted-foreground block",
                            "Device Push Token (optional / FCM token)"
                        }
                        input {
                            r#type: "text",
                            placeholder: "Auto-filled on Android or optional token",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{device_token_input}",
                            oninput: move |evt| {
                                device_token_input.set(evt.value());
                                device_endpoint_error.set(None);
                            },
                            onchange: move |evt| {
                                let raw = evt.value();
                                match push_notifications::save_device_push_token(Some(&raw)) {
                                    Ok(saved) => {
                                        device_token_input.set(saved.unwrap_or_default());
                                        device_endpoint_error.set(None);
                                    }
                                    Err(err) => {
                                        device_endpoint_error.set(Some(err));
                                    }
                                }
                            },
                        }
                    }
                }

                // HTTP Push Relay & NIP-XX Server Configuration
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1",
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-muted-foreground block",
                            "HTTP Push Relay URL (kind 22242 POST)"
                        }
                        input {
                            r#type: "url",
                            placeholder: "https://push.example.org/register",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{push_prefs.http_push_relay_url.clone().unwrap_or_default()}",
                            onchange: move |evt| {
                                let v = evt.value().trim().to_string();
                                spawn(async move {
                                    settings_store::update_push_preferences(|p| {
                                        p.http_push_relay_url = (!v.is_empty()).then_some(v);
                                    })
                                    .await;
                                });
                            },
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-muted-foreground block",
                            "NIP-XX Push Relay URL (wss://)"
                        }
                        input {
                            r#type: "url",
                            placeholder: "wss://push-relay.example.org",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{push_prefs.nip_xx_relay_url.clone().unwrap_or_default()}",
                            onchange: move |evt| {
                                let v = evt.value().trim().to_string();
                                spawn(async move {
                                    settings_store::update_push_preferences(|p| {
                                        p.nip_xx_relay_url = (!v.is_empty()).then_some(v);
                                    })
                                    .await;
                                });
                            },
                        }
                    }
                    div { class: "space-y-1 sm:col-span-2",
                        label { class: "text-xs font-medium text-muted-foreground block",
                            "NIP-XX Push Server Pubkey (64-char hex or npub)"
                        }
                        input {
                            r#type: "text",
                            placeholder: "Server pubkey for NIP-44 encrypted 3079/3080/3083 control events",
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{push_prefs.nip_xx_server_pubkey.clone().unwrap_or_default()}",
                            onchange: move |evt| {
                                let v = evt.value().trim().to_string();
                                spawn(async move {
                                    settings_store::update_push_preferences(|p| {
                                        p.nip_xx_server_pubkey = (!v.is_empty()).then_some(v);
                                    })
                                    .await;
                                });
                            },
                        }
                    }
                }

                // Marmot MIP-05 marmot-push-v2 Server KEM Configuration
                div { class: "space-y-2.5 pt-3 border-t border-border/60",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "text-xs font-semibold text-foreground",
                            "Marmot MIP-05 (marmot-push-v2 · X-Wing Post-Quantum KEM)"
                        }
                        span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-medium",
                            "Config saved locally · Token gossip & triggers pending"
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground leading-relaxed",
                        "Validates your push server's X-Wing (ML-KEM-768 + X25519) public key with a trial HPKE seal and saves the configuration locally. Automated MLS token gossip (kinds 447–449) and encrypted push trigger dispatch (kind 446) are not yet active."
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground block",
                                "MIP-05 Server Pubkey (hex)"
                            }
                            input {
                                r#type: "text",
                                placeholder: "64-char hex server pubkey",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{push_prefs.marmot_push_server_pubkey.clone().unwrap_or_default()}",
                                onchange: move |evt| {
                                    let v = evt.value().trim().to_string();
                                    spawn(async move {
                                        settings_store::update_push_preferences(|p| {
                                            p.marmot_push_server_pubkey = (!v.is_empty()).then_some(v);
                                        })
                                        .await;
                                    });
                                },
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground block",
                                "MIP-05 Relay Hint (wss://)"
                            }
                            input {
                                r#type: "url",
                                placeholder: "wss://marmot-push.example.org",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{push_prefs.marmot_push_relay_hint.clone().unwrap_or_default()}",
                                onchange: move |evt| {
                                    let v = evt.value().trim().to_string();
                                    spawn(async move {
                                        settings_store::update_push_preferences(|p| {
                                            p.marmot_push_relay_hint = (!v.is_empty()).then_some(v);
                                        })
                                        .await;
                                    });
                                },
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground block",
                                "Server X-Wing KEM Public Key (hex, 1216 B)"
                            }
                            input {
                                r#type: "text",
                                placeholder: "Hex-encoded MLKEM768-X25519 (0x647a) public key",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{push_prefs.marmot_push_server_kem_pk.clone().unwrap_or_default()}",
                                onchange: move |evt| {
                                    let v = evt.value().trim().to_string();
                                    spawn(async move {
                                        settings_store::update_push_preferences(|p| {
                                            p.marmot_push_server_kem_pk = (!v.is_empty()).then_some(v);
                                        })
                                        .await;
                                    });
                                },
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground block",
                                "Server Key ID (optional 16-char hex)"
                            }
                            input {
                                r#type: "text",
                                placeholder: "Derived automatically if omitted",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{push_prefs.marmot_push_server_key_id.clone().unwrap_or_default()}",
                                onchange: move |evt| {
                                    let v = evt.value().trim().to_string();
                                    mip05_validation_status.set(None);
                                    spawn(async move {
                                        settings_store::update_push_preferences(|p| {
                                            p.marmot_push_server_key_id = (!v.is_empty()).then_some(v);
                                        })
                                        .await;
                                    });
                                },
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 flex-wrap pt-1",
                        button {
                            r#type: "button",
                            disabled: *mip05_validating.read(),
                            class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent disabled:opacity-50 text-xs font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let p = SETTINGS.peek().push.clone();
                                mip05_validating.set(true);
                                spawn(async move {
                                    let res = crate::stores::social::marmot_store::validate_mip05_server_config(
                                        p.marmot_push_server_pubkey.as_deref().unwrap_or_default(),
                                        p.marmot_push_server_kem_pk.as_deref().unwrap_or_default(),
                                        p.marmot_push_server_key_id.as_deref().unwrap_or_default(),
                                        p.marmot_push_relay_hint.clone(),
                                    )
                                    .await;
                                    mip05_validation_status.set(Some(res));
                                    mip05_validating.set(false);
                                });
                            },
                            if *mip05_validating.read() {
                                "Validating X-Wing KEM…"
                            } else {
                                "Validate X-Wing KEM Config"
                            }
                        }
                        if let Some(res) = mip05_validation_status.read().as_ref() {
                            match res {
                                Ok(derived_id) => rsx! {
                                    span { class: "text-xs text-emerald-600 dark:text-emerald-400",
                                        "X-Wing KEM valid (derived key ID: {derived_id})"
                                    }
                                },
                                Err(err) => rsx! {
                                    span { class: "text-xs text-destructive",
                                        "{err}"
                                    }
                                },
                            }
                        }
                    }
                }

                // Sync / Deregister actions & live status
                div { class: "flex items-center gap-2 flex-wrap pt-2",
                    button {
                        r#type: "button",
                        disabled: !auth.is_authenticated || push_status.syncing,
                        class: "px-3.5 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 disabled:opacity-50 text-white text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            let current = SETTINGS.peek().clone();
                            spawn(async move {
                                let _ = push_notifications::sync_push_registrations(
                                    current.push,
                                    current.notifications,
                                )
                                .await;
                            });
                        },
                        if push_status.syncing {
                            "Syncing Push Registration..."
                        } else {
                            "Sync Push Registration"
                        }
                    }
                    if push_prefs.enabled {
                        button {
                            r#type: "button",
                            disabled: !auth.is_authenticated || push_status.syncing,
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent disabled:opacity-50 text-xs font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let current_push = SETTINGS.peek().push.clone();
                                spawn(async move {
                                    let _ = push_notifications::deregister_push_notifications(
                                        current_push,
                                    )
                                    .await;
                                    settings_store::update_push_preferences(|p| {
                                        p.enabled = false;
                                    })
                                    .await;
                                });
                            },
                            "Deregister Device"
                        }
                    }
                }

                if let Some(err) = device_endpoint_error.read().as_ref() {
                    p { class: "text-xs text-destructive pt-1", "{err}" }
                }
                if let Some(err) = push_status.last_error.as_ref() {
                    p { class: "text-xs text-destructive pt-1", "{err}" }
                } else if let Some(summary) = push_status.last_summary.as_ref() {
                    p { class: "text-xs text-emerald-600 dark:text-emerald-400 pt-1",
                        if let Some(ts) = push_status.last_sync_secs {
                            "{summary} (synced at {ts})"
                        } else {
                            "{summary}"
                        }
                    }
                }
                if push_status.pending_registration_sync {
                    p { class: "text-xs text-muted-foreground pt-1",
                        "Pending push registration sync with configured server."
                    }
                }
            }

            // 5. Messages & Protocol Feeds
            div { class: "rounded-2xl border border-border/70 bg-card p-2.5 shadow-xs",
                SettingsNavRow {
                    to: Route::SettingsMessages {},
                    title: "Messages & Protocols".to_string(),
                    subtitle: Some("Choose which protocols appear in /dms, NIP-29 layout, and Marmot defaults".to_string()),
                    icon: Some(rsx! { MessageCircleIcon { class: "w-4 h-4".to_string() } }),
                    tone: SettingsTone::Primary,
                }
            }
        }
    }
}
