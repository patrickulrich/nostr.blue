//! Dedicated Messaging & Protocol Feeds Settings Page (`/settings/messages`).
//!
//! Controls:
//! - Enabled messaging protocols in the unified `/dms` inbox & background watchers
//!   (`NIP-17`, `NIP-04` ON by default; `Marmot MLS`, `NIP-29`, `NIP-28` opt-in)
//! - NIP-29 relay-group inbox layout (`Inline` vs. `GroupedByRelay`)
//! - Marmot default disappearing message timer (`Off` / `1h` / `24h` / `7d` / `30d` / `90d`)
//! - Privacy-safe link previews toggle for Marmot chats (default Off)
//! - NIP-17 Known conversation media auto-decryption toggle

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{
    ClockIcon, LockIcon, MessageCircleIcon, PhoneCallIcon, ShieldIcon,
};
use crate::components::{
    SegmentedChoice, SettingsNavRow, SettingsSectionCard, SettingsSegmentedRow, SettingsStatusPill,
    SettingsToggleRow, SettingsTone,
};
use crate::routes::Route;
use crate::stores::dms;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::settings_store::{self, CallAllowlist};
use nostrblue_protocol::messaging_types::{ChatFeedType, Nip29InboxMode};

const DISAPPEARING_PRESETS: &[(u64, &str)] = &[
    (0, "Off"),
    (3_600, "1h"),
    (86_400, "24h"),
    (7 * 86_400, "7d"),
    (30 * 86_400, "30d"),
    (90 * 86_400, "90d"),
];

fn nip29_mode_to_value(mode: Nip29InboxMode) -> &'static str {
    match mode {
        Nip29InboxMode::Inline => "inline",
        Nip29InboxMode::GroupedByRelay => "grouped_by_relay",
    }
}

fn nip29_mode_from_value(val: &str) -> Nip29InboxMode {
    match val {
        "grouped_by_relay" => Nip29InboxMode::GroupedByRelay,
        _ => Nip29InboxMode::Inline,
    }
}

#[component]
pub fn SettingsMessages() -> Element {
    let prefs = dms::DM_PREFS.read().clone();
    let nip29_enabled = prefs.enabled_chat_feeds.contains(&ChatFeedType::Nip29);
    let enabled_count = prefs.enabled_chat_feeds.len();
    let kp_ready = nostrblue_core::lifecycle::MARMOT_KEY_PACKAGE_REF
        .read()
        .is_some();
    let marmot_enabled = prefs.enabled_chat_feeds.contains(&ChatFeedType::Marmot);
    let marmot_readiness = nostrblue_core::lifecycle::MARMOT_READINESS_STATE
        .read()
        .clone();
    let mut marmot_setup_busy = use_signal(|| false);
    let call_prefs = settings_store::SETTINGS.read().calls.clone();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Notifications,
            page_title: "Messages & Protocols".to_string(),
            page_subtitle: Some("Choose which protocols appear in /dms, NIP-29 layout, Marmot defaults, and WebRTC calls".to_string()),

            // 1. Unified Inbox Protocols
            SettingsSectionCard {
                title: "Unified Inbox Protocols".to_string(),
                description: Some("Select which messaging protocols appear in /dms and run background watchers. NIP-17 and NIP-04 are on by default; Marmot MLS, NIP-29, and NIP-28 are opt-in so external signers are never prompted unexpectedly.".to_string()),
                protocol_tag: Some("Synced · NIP-78".to_string()),
                icon: Some(rsx! { MessageCircleIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Primary,
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: format!("{enabled_count} active"),
                        tone: SettingsTone::Primary,
                    }
                }),

                div { class: "space-y-2.5",
                    for feed in ChatFeedType::ALL {
                        {
                            let checked = prefs.enabled_chat_feeds.contains(&feed);
                            rsx! {
                                SettingsToggleRow {
                                    key: "{feed.short_label()}",
                                    title: feed.label().to_string(),
                                    description: Some(feed.description().to_string()),
                                    checked,
                                    on_change: move |next| {
                                        dms::set_feed_enabled(feed, next);
                                    },
                                }
                            }
                        }
                    }
                }

                if nip29_enabled {
                    div { class: "pt-3 border-t border-border/60",
                        SettingsSegmentedRow {
                            title: "NIP-29 Relay Groups Layout".to_string(),
                            description: Some("Show joined NIP-29 relay groups inline alongside DMs, or collapse them into one folder row per relay.".to_string()),
                            options: vec![
                                SegmentedChoice::new("inline", "Inline"),
                                SegmentedChoice::new("grouped_by_relay", "Grouped by relay"),
                            ],
                            selected: nip29_mode_to_value(prefs.nip29_inbox_mode).to_string(),
                            on_select: move |val: String| {
                                dms::set_nip29_inbox_mode(nip29_mode_from_value(&val));
                            },
                        }
                    }
                }
            }

            // 2. Marmot (MLS) Privacy & Retention Defaults
            SettingsSectionCard {
                title: "Marmot (MLS) Defaults".to_string(),
                description: Some("End-to-end encrypted MLS messaging preferences, default disappearing timer, and KeyPackage status.".to_string()),
                protocol_tag: Some("RFC 9420 · MDK".to_string()),
                icon: Some(rsx! { LockIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Emerald,
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: if !marmot_enabled {
                            "Off (opt-in)".to_string()
                        } else if marmot_readiness.needs_setup_action {
                            "Needs setup".to_string()
                        } else if kp_ready {
                            "Ready".to_string()
                        } else {
                            "Enabled".to_string()
                        },
                        tone: if !marmot_enabled {
                            SettingsTone::Neutral
                        } else if marmot_readiness.needs_setup_action {
                            SettingsTone::Amber
                        } else if kp_ready {
                            SettingsTone::Emerald
                        } else {
                            SettingsTone::Primary
                        },
                    }
                }),

                if marmot_enabled && marmot_readiness.needs_setup_action {
                    div { class: "p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 flex flex-wrap items-center justify-between gap-2 text-xs mb-3",
                        div { class: "space-y-0.5 min-w-0 flex-1",
                            p { class: "font-semibold text-foreground", "Marmot prerequisites incomplete" }
                            p { class: "text-[11px] text-muted-foreground",
                                "{marmot_readiness.missing_items.join(\", \")}"
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *marmot_setup_busy.read(),
                            class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                            onclick: move |_| {
                                if *marmot_setup_busy.peek() {
                                    return;
                                }
                                marmot_setup_busy.set(true);
                                spawn(async move {
                                    let _ = crate::stores::social::marmot_store::finish_marmot_setup().await;
                                    marmot_setup_busy.set(false);
                                });
                            },
                            if *marmot_setup_busy.read() { "Setting up…" } else { "Complete Setup" }
                        }
                    }
                }

                div { class: "space-y-3",
                    div { class: "space-y-2",
                        div { class: "flex items-center gap-2",
                            ClockIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            span { class: "text-sm font-medium text-foreground",
                                "Default Disappearing Timer for New Chats"
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Pre-selects the 0x8005 retention period when creating a new Marmot chat or group. Existing groups keep their own epoch timer."
                        }
                        div { class: "flex flex-wrap gap-1.5 pt-0.5",
                            for &(secs, label) in DISAPPEARING_PRESETS {
                                {
                                    let active = prefs.marmot_default_disappearing_secs == secs;
                                    rsx! {
                                        button {
                                            key: "marmot-ttl-{secs}",
                                            r#type: "button",
                                            class: if active {
                                                "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                            } else {
                                                "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                dms::set_marmot_default_disappearing_secs(secs);
                                            },
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "pt-2 border-t border-border/60 space-y-2.5",
                        SettingsToggleRow {
                            title: "Fetch link previews in Marmot chats".to_string(),
                            description: Some("Off by default to prevent third-party servers from seeing URLs shared inside encrypted MLS groups.".to_string()),
                            checked: prefs.marmot_link_previews_enabled,
                            on_change: move |checked| {
                                dms::set_marmot_link_previews_enabled(checked);
                            },
                        }
                        SettingsNavRow {
                            to: Route::MarmotDevices {},
                            title: "Linked Devices & KeyPackages".to_string(),
                            subtitle: Some("Inspect active post-quantum & classical KeyPackages, rotate keys, and pair sibling devices via SAS emojis.".to_string()),
                            icon: Some(rsx! { LockIcon { class: "w-4 h-4".to_string() } }),
                            tone: SettingsTone::Emerald,
                        }
                    }
                }
            }

            // 3. Direct Message Media Privacy
            SettingsSectionCard {
                title: "Direct Message Media Privacy".to_string(),
                description: Some("Control automatic encrypted attachment decryption for NIP-17 conversations.".to_string()),
                protocol_tag: Some("NIP-17".to_string()),
                icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Cyan,

                SettingsToggleRow {
                    title: "Auto-decrypt media in Known conversations".to_string(),
                    description: Some("Automatically download and decrypt kind-15 encrypted attachments from known contacts. Message Requests always remain click-to-decrypt.".to_string()),
                    checked: prefs.auto_decrypt_known_media,
                    on_change: move |checked| {
                        dms::set_auto_decrypt_known_media(checked);
                    },
                }
            }

            // 4. Audio & Video Calls (NIP-AC · WebRTC)
            SettingsSectionCard {
                title: "Audio & Video Calls".to_string(),
                description: Some("Peer-to-peer WebRTC voice and video calls signaled over NIP-59 encrypted gift wraps. Off by default with zero background relay subscription overhead until enabled.".to_string()),
                protocol_tag: Some("NIP-AC · WebRTC".to_string()),
                icon: Some(rsx! { PhoneCallIcon { class: "w-5 h-5".to_string() } }),
                tone: if call_prefs.calls_enabled { SettingsTone::Emerald } else { SettingsTone::Primary },
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: if call_prefs.calls_enabled { "Enabled".to_string() } else { "Off".to_string() },
                        tone: if call_prefs.calls_enabled { SettingsTone::Emerald } else { SettingsTone::Neutral },
                    }
                }),

                div { class: "space-y-3",
                    SettingsToggleRow {
                        title: "Enable incoming audio & video calls".to_string(),
                        description: Some("Listen for encrypted NIP-AC call invitations (kind 21059) while signed in. Leave disabled for zero background relay overhead.".to_string()),
                        checked: call_prefs.calls_enabled,
                        on_change: move |enabled| {
                            spawn(async move {
                                settings_store::update_call_preferences(|calls| {
                                    calls.calls_enabled = enabled;
                                })
                                .await;
                            });
                        },
                    }

                    div { class: "pt-2 border-t border-border/60 space-y-3",
                        SettingsSegmentedRow {
                            title: "Who can call you".to_string(),
                            description: Some("Incoming call offers from pubkeys outside this allowlist are silently ignored without ringing.".to_string()),
                            options: vec![
                                SegmentedChoice::new(CallAllowlist::FollowingOnly.as_str(), "Following Only"),
                                SegmentedChoice::new(CallAllowlist::KnownContacts.as_str(), "Known Contacts"),
                                SegmentedChoice::new(CallAllowlist::Everyone.as_str(), "Everyone"),
                            ],
                            selected: call_prefs.allowlist.as_str().to_string(),
                            disabled: !call_prefs.calls_enabled,
                            on_select: move |val: String| {
                                let next = CallAllowlist::from_value(&val);
                                spawn(async move {
                                    settings_store::update_call_preferences(|calls| {
                                        calls.allowlist = next;
                                    })
                                    .await;
                                });
                            },
                        }

                        SettingsNavRow {
                            to: Route::SettingsPrivacy {},
                            title: "Call Privacy, TURN Relay & ICE Servers".to_string(),
                            subtitle: Some("Force TURN relay-only mode to hide your IP address and manage custom STUN/TURN servers.".to_string()),
                            icon: Some(rsx! { ShieldIcon { class: "w-4 h-4".to_string() } }),
                            tone: SettingsTone::Cyan,
                            badge: if call_prefs.force_relay_only {
                                Some("TURN only".to_string())
                            } else {
                                None
                            },
                            badge_tone: SettingsTone::Emerald,
                        }
                    }
                }
            }
        }
    }
}
