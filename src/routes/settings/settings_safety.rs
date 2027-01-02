//! Dedicated Safety & Content Moderation Settings Page (`/settings/safety`).
//!
//! Consolidates:
//! - NIP-36 Sensitive Content 3-state policy (`Blur | Show | Hide`)
//! - Follow-authored NIP-56 report warnings toggle (`warn_follow_reports`)
//! - Client-side Anti-Spam protection toggle (`anti_spam_enabled`)
//! - Count-badged portals to Blocked Users (`/settings/blocklist`), Muted Posts
//!   & Words (`/settings/muted`), and Subscribed Mute Sets (`/lists`).

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{
    EyeOffIcon, FlagIcon, ShieldIcon, TagIcon, XCircleIcon,
};
use crate::components::{
    SegmentedChoice, SettingsNavRow, SettingsSectionCard, SettingsSegmentedRow, SettingsToggleRow,
    SettingsTone,
};
use crate::routes::Route;
use crate::stores::ui::settings_store::{self, SensitiveContentPolicy, SETTINGS};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;

fn policy_to_value(p: SensitiveContentPolicy) -> &'static str {
    match p {
        SensitiveContentPolicy::Blur => "blur",
        SensitiveContentPolicy::Show => "show",
        SensitiveContentPolicy::Hide => "hide",
    }
}

fn policy_from_value(v: &str) -> SensitiveContentPolicy {
    match v {
        "show" => SensitiveContentPolicy::Show,
        "hide" => SensitiveContentPolicy::Hide,
        _ => SensitiveContentPolicy::Blur,
    }
}

#[component]
pub fn SettingsSafety() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let settings = SETTINGS.read().clone();
    let active_policy = settings.effective_sensitive_content_policy();

    let (blocked_count, muted_posts_count, muted_words_count) = nostr_client::MUTE_LIST_CACHE
        .read()
        .as_ref()
        .map(|c| {
            (
                c.blocked_users.len(),
                c.muted_posts.len(),
                c.muted_words.len(),
            )
        })
        .unwrap_or((0, 0, 0));
    let total_mutes = muted_posts_count + muted_words_count;

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::TrustSafety,
            page_title: "Safety & Moderation".to_string(),
            page_subtitle: Some("Content warnings, anti-spam screening, blocked users, and mutes".to_string()),

            // Sub-navigation tabs between Web of Trust & Content Safety
            div { class: "inline-flex p-1 rounded-xl bg-muted/60 border border-border/60 gap-1",
                Link {
                    to: Route::SettingsTrust {},
                    class: "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition",
                    "Web of Trust"
                }
                Link {
                    to: Route::SettingsSafety {},
                    class: "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-2xs text-xs font-semibold transition",
                    "Safety & Moderation"
                }
            }

            // 1. Sensitive Content & Screening Controls
            SettingsSectionCard {
                title: "Content Warnings & Automated Screening".to_string(),
                description: Some("Control how NIP-36 content warnings, NIP-56 peer reports, and untrusted spam bursts are handled across feeds and notifications.".to_string()),
                protocol_tag: Some("NIP-36 · NIP-56".to_string()),
                icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Emerald,

                SettingsSegmentedRow {
                    title: "Sensitive Content (NIP-36)".to_string(),
                    description: Some("Choose whether notes and media tagged with content warnings are blurred behind a reveal shield, shown immediately, or collapsed into a compact 1-line bar.".to_string()),
                    options: vec![
                        SegmentedChoice::new("blur", SensitiveContentPolicy::Blur.label()),
                        SegmentedChoice::new("show", SensitiveContentPolicy::Show.label()),
                        SegmentedChoice::new("hide", SensitiveContentPolicy::Hide.label()),
                    ],
                    selected: policy_to_value(active_policy).to_string(),
                    on_select: move |val: String| {
                        let policy = policy_from_value(&val);
                        spawn(async move {
                            settings_store::update_sensitive_content_policy(policy).await;
                        });
                    },
                }

                div { class: "space-y-2.5 pt-2",
                    SettingsToggleRow {
                        title: "Follow-authored report warnings".to_string(),
                        description: Some("Show a subtle warning banner on posts or notifications that accounts you follow have reported via NIP-56.".to_string()),
                        badge: Some("NIP-56".to_string()),
                        checked: settings.warn_follow_reports,
                        on_change: move |enabled| {
                            spawn(async move {
                                settings_store::update_warn_follow_reports(enabled).await;
                            });
                        },
                    }

                    SettingsToggleRow {
                        title: "Anti-spam screening for untrusted accounts".to_string(),
                        description: Some("Detect hashtag stuffing (>12 hashtags), mention spraying (>25 p-tags), and duplicate copy-paste campaigns from outside your Web of Trust.".to_string()),
                        checked: settings.anti_spam_enabled,
                        on_change: move |enabled| {
                            spawn(async move {
                                settings_store::update_anti_spam_enabled(enabled).await;
                            });
                        },
                    }
                }
            }

            // 2. Blocklist, Muted Posts/Words & Subscribed Mute Sets
            SettingsSectionCard {
                title: "Blocks, Mutes & Community Lists".to_string(),
                description: Some(if auth.is_authenticated {
                    "Manage your personal NIP-51 mute list (kind 10000) and subscribed community mute sets.".to_string()
                } else {
                    "Sign in to sync and manage your personal NIP-51 blocklist and muted words.".to_string()
                }),
                protocol_tag: Some("NIP-51".to_string()),
                icon: Some(rsx! { FlagIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Amber,

                div { class: "space-y-2.5",
                    SettingsNavRow {
                        to: Route::SettingsBlocklist {},
                        title: "Blocked Users".to_string(),
                        subtitle: Some("Accounts hidden from all feeds, threads, DMs, and notifications".to_string()),
                        icon: Some(rsx! { XCircleIcon { class: "w-4 h-4".to_string() } }),
                        tone: SettingsTone::Destructive,
                        badge: (blocked_count > 0).then(|| blocked_count.to_string()),
                        badge_tone: SettingsTone::Destructive,
                    }

                    SettingsNavRow {
                        to: Route::SettingsMuted {},
                        title: "Muted Posts & Hidden Words".to_string(),
                        subtitle: Some("Individual threads and case-insensitive keyword filters".to_string()),
                        icon: Some(rsx! { EyeOffIcon { class: "w-4 h-4".to_string() } }),
                        tone: SettingsTone::Amber,
                        badge: (total_mutes > 0).then(|| total_mutes.to_string()),
                        badge_tone: SettingsTone::Amber,
                    }

                    SettingsNavRow {
                        to: Route::Lists {},
                        title: "Subscribed Mute Sets & Lists".to_string(),
                        subtitle: Some("Browse and subscribe to shared NIP-51 mute sets (kinds 30029 / 10026)".to_string()),
                        icon: Some(rsx! { TagIcon { class: "w-4 h-4".to_string() } }),
                        tone: SettingsTone::Neutral,
                    }
                }
            }
        }
    }
}
