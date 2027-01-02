//! Dedicated Web of Trust Settings Page (`/settings/trust`).
//!
//! Features:
//! - Live local trust-graph coverage hero (direct follows, 2nd-hop network, NIP-85 providers)
//! - Interactive `wot_min_score` slider (`0..=100`) paired with a live pure-SVG
//!   25-bucket score-distribution histogram showing passing vs filtered accounts
//! - Brainstorm GrapeRank search opt-in toggle
//! - NIP-85 Trusted Assertion Providers bridge (`/attestations`)
//! - Clear "Where Web of Trust applies" matrix + quick nav to Content Safety

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{
    CheckCircleIcon, RefreshIcon, SearchIcon, ShieldIcon, UsersIcon,
};
use crate::components::{
    SettingsNavRow, SettingsSectionCard, SettingsStatusPill, SettingsToggleRow, SettingsTone,
};
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::ui::settings_store::{self, SETTINGS};
use dioxus::prelude::*;

#[component]
pub fn SettingsTrust() -> Element {
    let settings = SETTINGS.read().clone();
    let mut draft_score = use_signal(|| SETTINGS.peek().wot_min_score);
    let mut rebuilding = use_signal(|| false);

    // Keep local slider synchronized if remote NIP-78 blob updates `wot_min_score`.
    let persisted_score = settings.wot_min_score;
    use_effect(use_reactive!(|persisted_score| {
        if *draft_score.peek() != persisted_score {
            draft_score.set(persisted_score);
        }
    }));

    let summary = wot_store::trust_graph_summary();
    let min_score = *draft_score.read();
    let passing_count = summary.count_at_least(min_score);

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::TrustSafety,
            page_title: "Web of Trust".to_string(),
            page_subtitle: Some("Decentralized trust graph, score threshold, and NIP-85 assertions".to_string()),

            // Sub-navigation tabs between Web of Trust & Content Safety
            div { class: "inline-flex p-1 rounded-xl bg-muted/60 border border-border/60 gap-1",
                Link {
                    to: Route::SettingsTrust {},
                    class: "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-2xs text-xs font-semibold transition",
                    "Web of Trust"
                }
                Link {
                    to: Route::SettingsSafety {},
                    class: "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition",
                    "Safety & Moderation"
                }
            }

            // 1. Live Local Trust Graph Hero
            SettingsSectionCard {
                title: "Your Decentralized Trust Graph".to_string(),
                description: Some("Built locally from your follows (1st hop), their follows (2nd hop), and optional NIP-85 trusted assertion providers — zero central gatekeepers.".to_string()),
                protocol_tag: Some("2-Hop · NIP-85".to_string()),
                icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Emerald,
                header_action: Some(rsx! {
                    div { class: "flex items-center gap-2",
                        SettingsStatusPill {
                            label: if summary.active { "Active".to_string() } else { "Inactive".to_string() },
                            tone: if summary.active { SettingsTone::Emerald } else { SettingsTone::Neutral },
                        }
                        button {
                            r#type: "button",
                            disabled: *rebuilding.read(),
                            title: "Rebuild local Web of Trust index from database",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                rebuilding.set(true);
                                spawn(async move {
                                    wot_store::refresh_local_wot_from_db().await;
                                    rebuilding.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if *rebuilding.read() {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            "Rebuild"
                        }
                    }
                }),

                div { class: "grid grid-cols-3 gap-3",
                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                        div { class: "text-[11px] font-medium text-muted-foreground", "Direct Follows" }
                        div { class: "text-xl font-bold text-foreground tabular-nums mt-0.5",
                            "{summary.direct_follows}"
                        }
                        div { class: "text-[11px] text-emerald-600 dark:text-emerald-400 mt-0.5",
                            "Always trusted"
                        }
                    }
                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                        div { class: "text-[11px] font-medium text-muted-foreground", "2nd-Hop Network" }
                        div { class: "text-xl font-bold text-foreground tabular-nums mt-0.5",
                            "{summary.second_hop_accounts}"
                        }
                        div { class: "text-[11px] text-muted-foreground mt-0.5",
                            "Friends of follows"
                        }
                    }
                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                        div { class: "text-[11px] font-medium text-muted-foreground", "NIP-85 Providers" }
                        div { class: "text-xl font-bold text-foreground tabular-nums mt-0.5",
                            "{summary.nip85_providers}"
                        }
                        div { class: "text-[11px] text-muted-foreground mt-0.5 tabular-nums",
                            "{summary.nip85_scored_accounts} ranked"
                        }
                    }
                }
            }

            // 2. Interactive Score Threshold Slider + Pure-SVG 25-Bucket Histogram
            SettingsSectionCard {
                title: "Minimum Trust Score Threshold".to_string(),
                description: Some("Accounts scoring at or above this threshold pass Web of Trust filters across Notifications, DMs, Home, Photos, Articles, Polls, and Search. Direct follows always pass.".to_string()),
                icon: Some(rsx! { UsersIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Primary,
                header_action: Some(rsx! {
                    SettingsStatusPill {
                        label: format!("Score ≥ {min_score}"),
                        tone: SettingsTone::Primary,
                    }
                }),

                div { class: "space-y-4",
                    // Pure-SVG 25-bucket score distribution histogram
                    div { class: "rounded-xl bg-muted/35 border border-border/60 p-4 space-y-2.5",
                        div { class: "flex items-center justify-between gap-2 text-xs",
                            span { class: "font-medium text-foreground",
                                "Score Distribution (0 – 100)"
                            }
                            span { class: "text-emerald-600 dark:text-emerald-400 font-semibold tabular-nums",
                                "{passing_count} / {summary.total_scored_accounts} scored accounts pass"
                            }
                        }
                        WotScoreHistogram {
                            histogram: summary.score_histogram,
                            min_score,
                        }
                        div { class: "flex items-center justify-between text-[11px] text-muted-foreground tabular-nums",
                            span { "0 (Permissive)" }
                            span { "25 (Default)" }
                            span { "50 (Balanced)" }
                            span { "75 (Strict)" }
                            span { "100" }
                        }
                    }

                    // Range slider + presets
                    div { class: "space-y-2",
                        input {
                            r#type: "range",
                            min: "0",
                            max: "100",
                            step: "1",
                            value: "{min_score}",
                            aria_label: "Minimum Web of Trust score",
                            class: "w-full accent-blue-500 cursor-pointer",
                            oninput: move |evt| {
                                if let Ok(v) = evt.value().parse::<u8>() {
                                    draft_score.set(v.min(100));
                                }
                            },
                            onchange: move |evt| {
                                if let Ok(v) = evt.value().parse::<u8>() {
                                    let clamped = v.min(100);
                                    draft_score.set(clamped);
                                    spawn(async move {
                                        settings_store::update_wot_min_score(clamped).await;
                                    });
                                }
                            },
                        }
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            for (preset, label) in [
                                (10u8, "Open (10)"),
                                (25u8, "Balanced (25)"),
                                (50u8, "Focused (50)"),
                                (75u8, "Strict (75)"),
                            ] {
                                {
                                    let is_cur = min_score == preset;
                                    rsx! {
                                        button {
                                            key: "preset-{preset}",
                                            r#type: "button",
                                            class: if is_cur {
                                                "px-2.5 py-1 rounded-lg bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 text-xs font-semibold cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-lg bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent text-xs font-medium cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                draft_score.set(preset);
                                                spawn(async move {
                                                    settings_store::update_wot_min_score(preset).await;
                                                });
                                            },
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 3. External WoT & NIP-85 Trusted Assertion Providers
            SettingsSectionCard {
                title: "Trusted Assertion Providers & Search Ranking".to_string(),
                description: Some("Optionally augment your local 2-hop graph with NIP-85 Kind 10040 providers or Brainstorm GrapeRank search.".to_string()),
                protocol_tag: Some("NIP-85 · Kind 10040".to_string()),
                icon: Some(rsx! { SearchIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Cyan,

                SettingsToggleRow {
                    title: "Brainstorm Web-of-Trust Search".to_string(),
                    description: Some("Rank search results and Marketplace Trusted Sellers through Brainstorm's GrapeRank API. Disable to stop all external Brainstorm requests.".to_string()),
                    checked: settings.enable_brainstorm_wot,
                    disabled: *settings_store::SETTINGS_LOADING.read(),
                    on_change: move |enabled| {
                        spawn(async move {
                            settings_store::update_brainstorm_wot_enabled(enabled).await;
                        });
                    },
                }

                SettingsNavRow {
                    to: Route::Attestations { author: None },
                    title: "Manage NIP-85 Trusted Providers & Attestations".to_string(),
                    subtitle: Some("Inspect and configure Kind 10040 assertion providers and peer attestations".to_string()),
                    icon: Some(rsx! { ShieldIcon { class: "w-4 h-4".to_string() } }),
                    tone: SettingsTone::Emerald,
                    badge: if summary.nip85_providers > 0 {
                        Some(format!("{} active", summary.nip85_providers))
                    } else {
                        None
                    },
                    badge_tone: SettingsTone::Emerald,
                }
            }

            // 4. Where Web of Trust Applies Matrix
            SettingsSectionCard {
                title: "Where Web of Trust Applies".to_string(),
                description: Some("Your threshold automatically powers these surfaces across nostr.blue.".to_string()),
                icon: Some(rsx! { CheckCircleIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Neutral,

                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5 text-xs",
                    for (surface, behavior) in [
                        ("Notifications & OS Alerts", "Filters WoT audience mode, collapses out-of-network runs, and gates background OS alerts."),
                        ("Direct Messages", "Routes unknown senders into Message Requests instead of your primary inbox."),
                        ("Open Discovery Feeds", "Powers the 1-tap WoT pill across Home, Photos, Videos, Articles, Polls, Wiki, and Pins."),
                        ("Replies & Comments", "Sorts trusted voices first and collapses consecutive outside-network replies."),
                    ] {
                        div {
                            key: "{surface}",
                            class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1",
                            div { class: "font-semibold text-foreground", "{surface}" }
                            p { class: "text-muted-foreground leading-relaxed", "{behavior}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn WotScoreHistogram(histogram: [u32; 25], min_score: u8) -> Element {
    let max_bucket = histogram.iter().copied().max().unwrap_or(0).max(1);
    let threshold_x = (f64::from(min_score) / 100.0) * 250.0;

    rsx! {
        svg {
            view_box: "0 0 250 64",
            class: "w-full h-[64px] overflow-visible",
            role: "img",
            "aria-label": "Web of Trust score distribution histogram",
            for (idx, &count) in histogram.iter().enumerate() {
                {
                    let x = (idx as f64) * 10.0 + 1.0;
                    let bucket_max = if idx == 24 {
                        100u8
                    } else {
                        ((idx as u8) * 4).saturating_add(3)
                    };
                    let passes = bucket_max >= min_score;
                    let bar_h = if count == 0 {
                        3.0
                    } else {
                        ((f64::from(count) / f64::from(max_bucket)) * 54.0).max(5.0)
                    };
                    let y = 60.0 - bar_h;
                    let fill_cls = if count == 0 {
                        "fill-muted-foreground/15"
                    } else if passes {
                        "fill-emerald-500/80 dark:fill-emerald-400/85"
                    } else {
                        "fill-muted-foreground/35"
                    };
                    let range_start = (idx as u8) * 4;
                    rsx! {
                        rect {
                            key: "hist-{idx}",
                            x: "{x:.1}",
                            y: "{y:.1}",
                            width: "8",
                            height: "{bar_h:.1}",
                            rx: "2.5",
                            class: "{fill_cls} transition-all",
                            title { "Score {range_start}–{bucket_max}: {count} accounts" }
                        }
                    }
                }
            }
            // Live threshold cursor line
            line {
                x1: "{threshold_x:.1}",
                y1: "2",
                x2: "{threshold_x:.1}",
                y2: "62",
                stroke_width: "2",
                stroke_dasharray: "3 2",
                class: "stroke-blue-500",
            }
        }
    }
}
