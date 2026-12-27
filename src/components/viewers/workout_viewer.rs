//! Workout detail viewer for NIP-101e kind-1301 events.
//!
//! Renders the full [`WorkoutCard`], an optional **Splits Breakdown** card
//! with per-split lap durations and proportional pace bars when the event
//! carries `split` tags, and the NIP-22 comment thread below.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::ClockIcon;
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::workout::units::{self, WorkoutUnits};
use crate::components::WorkoutCard;
use crate::hooks::{use_comment_thread, use_mute_block_cache, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::utils::nips::nip101e::{self, format_duration_time, Split};
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;

/// Format a per-split lap time compactly (`M:SS` when under an hour, else `H:MM:SS`).
fn format_lap_duration(seconds: u64) -> String {
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[component]
fn SplitsBreakdownCard(splits: Vec<Split>, unit_label: String) -> Element {
    let mut sorted = splits;
    sorted.sort_compact_by_key(|s| s.number);

    // Compute per-split lap delta from cumulative elapsed times.
    let mut rows: Vec<(u32, u64, u64)> = Vec::with_capacity(sorted.len());
    let mut prev_cum = 0u64;
    for split in &sorted {
        let lap = split.cumulative_seconds.saturating_sub(prev_cum);
        rows.push((split.number, lap, split.cumulative_seconds));
        prev_cum = split.cumulative_seconds;
    }

    let max_lap = rows.iter().map(|(_, lap, _)| *lap).max().unwrap_or(1).max(1);
    let min_lap = rows
        .iter()
        .filter(|(_, lap, _)| *lap > 0)
        .map(|(_, lap, _)| *lap)
        .min()
        .unwrap_or(0);

    rsx! {
        section { class: "mx-4 my-4 bg-card border border-border/60 rounded-2xl p-4 space-y-3",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    ClockIcon { class: "w-4 h-4 text-blue-500".to_string() }
                    h2 { class: "text-sm font-bold text-foreground", "Splits Breakdown" }
                }
                span { class: "text-xs text-muted-foreground tabular-nums",
                    "{rows.len()} {unit_label} splits"
                }
            }
            div { class: "space-y-2",
                for (num, lap, cum) in rows {
                    {
                        let width_pct = ((lap as f64 / max_lap as f64) * 100.0).clamp(8.0, 100.0);
                        let is_fastest = min_lap > 0 && lap == min_lap && sorted.len() > 1;
                        let bar_cls = if is_fastest {
                            "bg-emerald-500"
                        } else {
                            "bg-blue-500/80"
                        };
                        let lap_str = format_lap_duration(lap);
                        let cum_str = format_duration_time(cum);
                        rsx! {
                            div {
                                key: "split-{num}",
                                class: "grid grid-cols-[52px_1fr_64px_76px] items-center gap-2 text-xs",
                                span { class: "font-medium text-muted-foreground tabular-nums",
                                    "{unit_label} {num}"
                                }
                                div { class: "h-2 rounded-full bg-muted/60 overflow-hidden",
                                    div {
                                        class: "h-full rounded-full {bar_cls} transition-all",
                                        style: "width: {width_pct:.1}%;",
                                    }
                                }
                                span {
                                    class: if is_fastest {
                                        "text-right font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums"
                                    } else {
                                        "text-right font-semibold text-foreground tabular-nums"
                                    },
                                    "{lap_str}"
                                }
                                span { class: "text-right text-[11px] text-muted-foreground tabular-nums",
                                    "{cum_str}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn WorkoutViewer(note_id: String) -> Element {
    let viewer = use_viewer_event(Some(ViewerEventRef::EventId(note_id)), None);
    let thread = use_comment_thread(use_memo(move || {
        viewer.event.read().as_ref().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let units_pref = units::effective_units();

    let content = viewer.event.read().clone().map(|event| {
        let root = event.clone();
        let parsed = nip101e::parse_workout(&event).ok();
        let splits = parsed
            .as_ref()
            .map(|w| w.splits.clone())
            .unwrap_or_default();
        let split_unit = parsed
            .as_ref()
            .and_then(|w| w.distance.as_ref())
            .and_then(|d| d.unit.as_deref())
            .map(|u| match u {
                "mi" => "Mi".to_string(),
                _ => "Km".to_string(),
            })
            .unwrap_or_else(|| match units_pref {
                WorkoutUnits::Imperial => "Mi".to_string(),
                WorkoutUnits::Metric => "Km".to_string(),
            });
        rsx! {
            div { class: "border-b border-border",
                WorkoutCard {
                    event,
                    replies_count: Some(thread.known_total()),
                    on_comment_created: move |comment_event: NostrEvent| {
                        thread.add.call(comment_event);
                    },
                }
            }
            if !splits.is_empty() {
                SplitsBreakdownCard {
                    splits,
                    unit_label: split_unit,
                }
            }
            CommentThreadSection {
                thread,
                root: root.clone(),
                reply_root: Some(root),
                cached_muted_posts: cached_muted_posts.read().clone(),
                cached_blocked_users: cached_blocked_users.read().clone(),
                cached_muted_words: cached_muted_words.read().clone(),
            }
        }
    });
    rsx! {
        ViewerShell {
            back_to: Route::Workouts {},
            back_label: "Back to Workouts".to_string(),
            title: "Workout".to_string(),
            what: "workout".to_string(),
            not_found_picture: String::new(),
            on_retry: Some(viewer.refresh),
            loading: viewer.loading,
            error: viewer.error,
            content,
        }
    }
}
