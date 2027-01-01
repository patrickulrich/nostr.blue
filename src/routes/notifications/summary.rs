//! Rolling 24h / 7d notification activity summary & lightweight pure-SVG
//! 7-day engagement/zaps trend chart (zero external chart dependencies).

use super::loader::{extract_zap_amount, get_timestamp};
use super::{NotificationFilter, NotificationType};
use crate::components::icons::{
    AtSignIcon, BarChartIcon, BoltIcon, ChevronDownIcon, ChevronUpIcon, HeartIcon,
    MessageCircleIcon, Repeat2Icon,
};
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::notification_policy::local_epoch_day;

/// Time window shown by the interactive summary strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SummaryPeriod {
    #[default]
    Last24h,
    Last7d,
}

impl SummaryPeriod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Last24h => "24h",
            Self::Last7d => "7d",
        }
    }
}

/// Metric series displayed inside the collapsible 7-day pure-SVG bar chart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChartMetric {
    #[default]
    Engagement,
    Sats,
}

/// Aggregated summary counts for the selected rolling period (`24h` or `7d`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivitySummary {
    pub replies: usize,
    pub mentions: usize,
    pub reposts: usize,
    pub reactions: usize,
    pub zap_sats: u64,
    pub zap_count: usize,
}

impl ActivitySummary {
    pub fn has_any(self) -> bool {
        self.replies + self.mentions + self.reposts + self.reactions + self.zap_count > 0
            || self.zap_sats > 0
    }
}

/// One local calendar day bucket inside the 7-day trend chart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DailyActivityBucket {
    pub day_label: String,
    pub replies: usize,
    pub mentions: usize,
    pub reposts: usize,
    pub reactions: usize,
    pub zap_sats: u64,
    pub zap_count: usize,
}

impl DailyActivityBucket {
    pub fn total_engagement(&self) -> usize {
        self.replies + self.mentions + self.reposts + self.reactions + self.zap_count
    }
}

fn short_weekday_for_epoch_day(epoch_day: i64, today_day: i64) -> String {
    if epoch_day == today_day {
        return "Today".to_string();
    }
    // Unix epoch day 0 (1970-01-01) was Thursday.
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let idx = epoch_day.rem_euclid(7) as usize;
    DAYS[idx].to_string()
}

/// Pure, local-timezone-aware computation of the rolling `24h` / `7d` summary
/// totals and 7-day chart buckets (oldest first: `-6..=0`).
pub fn compute_activity_summary(
    items: &[NotificationType],
    my_pubkey: Option<&nostr::key::PublicKey>,
    now_secs: u64,
    tz_offset_secs: i32,
    period: SummaryPeriod,
) -> (ActivitySummary, Vec<DailyActivityBucket>) {
    let today_day = local_epoch_day(now_secs, tz_offset_secs);
    let cutoff_24h = now_secs.saturating_sub(86_400);
    let min_7d_day = today_day - 6;

    let mut buckets: Vec<DailyActivityBucket> = (0..7)
        .map(|offset| {
            let day = min_7d_day + offset;
            DailyActivityBucket {
                day_label: short_weekday_for_epoch_day(day, today_day),
                ..Default::default()
            }
        })
        .collect();

    let mut summary = ActivitySummary::default();
    let mut seen_bolt12_hashes = std::collections::HashSet::<String>::new();
    let mut seen_onchain_txids = std::collections::HashSet::<String>::new();

    for notif in items {
        let ts = get_timestamp(notif);
        let day = local_epoch_day(ts, tz_offset_secs);
        let in_7d = day >= min_7d_day && day <= today_day;
        let in_period = match period {
            SummaryPeriod::Last24h => ts >= cutoff_24h,
            SummaryPeriod::Last7d => in_7d,
        };
        let bucket_idx = if in_7d {
            Some((day - min_7d_day) as usize)
        } else {
            None
        };

        match notif {
            NotificationType::Reply(_) => {
                if in_period {
                    summary.replies += 1;
                }
                if let Some(i) = bucket_idx {
                    buckets[i].replies += 1;
                }
            }
            NotificationType::Mention(_) => {
                if in_period {
                    summary.mentions += 1;
                }
                if let Some(i) = bucket_idx {
                    buckets[i].mentions += 1;
                }
            }
            NotificationType::Repost(_) | NotificationType::Quote(_) => {
                if in_period {
                    summary.reposts += 1;
                }
                if let Some(i) = bucket_idx {
                    buckets[i].reposts += 1;
                }
            }
            NotificationType::Reaction(_) => {
                if in_period {
                    summary.reactions += 1;
                }
                if let Some(i) = bucket_idx {
                    buckets[i].reactions += 1;
                }
            }
            NotificationType::Zap(ev) => {
                // Fail closed: only count verified NIP-57 zaps addressed to `my_pubkey`.
                if let Some(sats) = extract_zap_amount(ev, my_pubkey) {
                    if in_period {
                        summary.zap_count += 1;
                        summary.zap_sats = summary.zap_sats.saturating_add(sats);
                    }
                    if let Some(i) = bucket_idx {
                        buckets[i].zap_count += 1;
                        buckets[i].zap_sats = buckets[i].zap_sats.saturating_add(sats);
                    }
                }
            }
            NotificationType::Bolt12Zap(ev) => {
                if let Ok(verified) = nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(ev) {
                    let recipient_ok = my_pubkey.is_none_or(|pk| {
                        verified.recipient_pubkey.eq_ignore_ascii_case(&pk.to_hex())
                    });
                    if recipient_ok
                        && seen_bolt12_hashes
                            .insert(verified.payment_hash_hex.to_ascii_lowercase())
                    {
                        let sats = verified.amount_msats / 1_000;
                        if in_period {
                            summary.zap_count += 1;
                            summary.zap_sats = summary.zap_sats.saturating_add(sats);
                        }
                        if let Some(i) = bucket_idx {
                            buckets[i].zap_count += 1;
                            buckets[i].zap_sats = buckets[i].zap_sats.saturating_add(sats);
                        }
                    }
                }
            }
            NotificationType::OnchainZap(ev) => {
                if let Some(verified) =
                    crate::services::aggregation::OnchainZapVerifier::peek_verified(ev)
                    && let Some(sats) = verified.status.confirmed_sats()
                {
                    let recipient_ok = my_pubkey.is_none_or(|pk| {
                        verified.recipient_pubkey.eq_ignore_ascii_case(&pk.to_hex())
                    });
                    if recipient_ok && seen_onchain_txids.insert(verified.txid.to_ascii_lowercase())
                    {
                        if in_period {
                            summary.zap_count += 1;
                            summary.zap_sats = summary.zap_sats.saturating_add(sats);
                        }
                        if let Some(i) = bucket_idx {
                            buckets[i].zap_count += 1;
                            buckets[i].zap_sats = buckets[i].zap_sats.saturating_add(sats);
                        }
                    }
                }
            }
            #[cfg(feature = "cashu")]
            NotificationType::Nutzap(ev) => {
                // Fail closed: only count verified/redeemed Nutzaps from trusted mints.
                if let Some(sats) = super::loader::extract_nutzap_amount(ev) {
                    if in_period {
                        summary.zap_count += 1;
                        summary.zap_sats = summary.zap_sats.saturating_add(sats);
                    }
                    if let Some(i) = bucket_idx {
                        buckets[i].zap_count += 1;
                        buckets[i].zap_sats = buckets[i].zap_sats.saturating_add(sats);
                    }
                }
            }
            _ => {}
        }
    }

    (summary, buckets)
}

/// Interactive Activity Summary Bar + Collapsible 7-Day Pure-SVG Trend Chart.
#[component]
pub fn NotificationSummaryStrip(
    summary: ActivitySummary,
    buckets: Vec<DailyActivityBucket>,
    period: SummaryPeriod,
    active_filter: NotificationFilter,
    on_toggle_filter: EventHandler<NotificationFilter>,
) -> Element {
    let mut show_chart = use_signal(|| false);
    let mut chart_metric = use_signal(|| ChartMetric::Engagement);

    if !summary.has_any() && buckets.iter().all(|b| b.total_engagement() == 0 && b.zap_sats == 0) {
        return rsx! {};
    }

    let pill_cls = |target: NotificationFilter, active_tone: &'static str| {
        if active_filter == target {
            format!(
                "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold border transition cursor-pointer shrink-0 {active_tone}"
            )
        } else {
            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border border-transparent bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0".to_string()
        }
    };
    let replies_cls = pill_cls(
        NotificationFilter::Replies,
        "bg-blue-500/15 text-blue-600 dark:text-blue-400 border-blue-500/30",
    );
    let mentions_cls = pill_cls(
        NotificationFilter::Mentions,
        "bg-violet-500/15 text-violet-600 dark:text-violet-400 border-violet-500/30",
    );
    let reposts_cls = pill_cls(
        NotificationFilter::Reposts,
        "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30",
    );
    let reactions_cls = pill_cls(
        NotificationFilter::Reactions,
        "bg-rose-500/15 text-rose-600 dark:text-rose-400 border-rose-500/30",
    );
    let zaps_cls = pill_cls(
        NotificationFilter::Zaps,
        "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30",
    );

    rsx! {
        div { class: "border-t border-border/50 px-3 sm:px-4 py-2 space-y-2.5",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide min-w-0",
                    button {
                        r#type: "button",
                        title: "Filter by replies & comments ({period.label()})",
                        class: "{replies_cls}",
                        onclick: move |_| on_toggle_filter.call(NotificationFilter::Replies),
                        MessageCircleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "tabular-nums", "{summary.replies}" }
                    }
                    button {
                        r#type: "button",
                        title: "Filter by mentions ({period.label()})",
                        class: "{mentions_cls}",
                        onclick: move |_| on_toggle_filter.call(NotificationFilter::Mentions),
                        AtSignIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "tabular-nums", "{summary.mentions}" }
                    }
                    button {
                        r#type: "button",
                        title: "Filter by reposts & quotes ({period.label()})",
                        class: "{reposts_cls}",
                        onclick: move |_| on_toggle_filter.call(NotificationFilter::Reposts),
                        Repeat2Icon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "tabular-nums", "{summary.reposts}" }
                    }
                    button {
                        r#type: "button",
                        title: "Filter by reactions ({period.label()})",
                        class: "{reactions_cls}",
                        onclick: move |_| on_toggle_filter.call(NotificationFilter::Reactions),
                        HeartIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "tabular-nums", "{summary.reactions}" }
                    }
                    button {
                        r#type: "button",
                        title: "Filter by zaps ({period.label()})",
                        class: "{zaps_cls}",
                        onclick: move |_| on_toggle_filter.call(NotificationFilter::Zaps),
                        BoltIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "tabular-nums whitespace-nowrap",
                            if summary.zap_sats > 0 {
                                "{format_sats_exact(summary.zap_sats)}"
                            } else {
                                "{summary.zap_count}"
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_expanded: *show_chart.read(),
                    title: "Toggle 7-day activity chart",
                    class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg text-xs text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer",
                    onclick: move |_| {
                        let cur = *show_chart.peek();
                        show_chart.set(!cur);
                    },
                    BarChartIcon { class: "w-3.5 h-3.5".to_string() }
                    if *show_chart.read() {
                        ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                    } else {
                        ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            if *show_chart.read() {
                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3 space-y-2.5",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "7-Day Activity"
                        }
                        div { class: "inline-flex p-0.5 rounded-lg bg-muted border border-border/60 text-[11px]",
                            button {
                                r#type: "button",
                                class: if *chart_metric.read() == ChartMetric::Engagement {
                                    "px-2 py-0.5 rounded-md bg-background text-foreground font-semibold shadow-2xs cursor-pointer"
                                } else {
                                    "px-2 py-0.5 rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| chart_metric.set(ChartMetric::Engagement),
                                "Activity"
                            }
                            button {
                                r#type: "button",
                                class: if *chart_metric.read() == ChartMetric::Sats {
                                    "px-2 py-0.5 rounded-md bg-background text-foreground font-semibold shadow-2xs cursor-pointer"
                                } else {
                                    "px-2 py-0.5 rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| chart_metric.set(ChartMetric::Sats),
                                "Sats"
                            }
                        }
                    }
                    ActivitySparkChart {
                        buckets: buckets.clone(),
                        metric: *chart_metric.read(),
                    }
                }
            }
        }
    }
}

#[component]
fn ActivitySparkChart(buckets: Vec<DailyActivityBucket>, metric: ChartMetric) -> Element {
    let max_val: u64 = buckets
        .iter()
        .map(|b| match metric {
            ChartMetric::Engagement => b.total_engagement() as u64,
            ChartMetric::Sats => b.zap_sats,
        })
        .max()
        .unwrap_or(0)
        .max(1);

    let bar_fill = match metric {
        ChartMetric::Engagement => "fill-blue-500/80 dark:fill-blue-400/85",
        ChartMetric::Sats => "fill-amber-500/85 dark:fill-amber-400/85",
    };

    rsx! {
        div { class: "w-full",
            svg {
                view_box: "0 0 280 76",
                class: "w-full h-[76px] overflow-visible",
                role: "img",
                "aria-label": "7-day notification activity bar chart",
                for (idx, bucket) in buckets.iter().enumerate() {
                    {
                        let val = match metric {
                            ChartMetric::Engagement => bucket.total_engagement() as u64,
                            ChartMetric::Sats => bucket.zap_sats,
                        };
                        let x = (idx as f64) * 40.0 + 9.0;
                        let bar_h = if val == 0 {
                            3.0
                        } else {
                            ((val as f64 / max_val as f64) * 48.0).max(5.0)
                        };
                        let y = 56.0 - bar_h;
                        let fill_class = if val == 0 {
                            "fill-muted-foreground/20"
                        } else {
                            bar_fill
                        };
                        let val_label = match metric {
                            ChartMetric::Engagement => val.to_string(),
                            ChartMetric::Sats => {
                                if val >= 1_000 {
                                    format!("{}k", val / 1_000)
                                } else {
                                    val.to_string()
                                }
                            }
                        };
                        rsx! {
                            g { key: "bar-{idx}",
                                rect {
                                    x: "{x:.1}",
                                    y: "{y:.1}",
                                    width: "22",
                                    height: "{bar_h:.1}",
                                    rx: "5",
                                    class: "{fill_class} transition-all",
                                    title { "{bucket.day_label}: {val_label}" }
                                }
                                if val > 0 {
                                    text {
                                        x: "{x + 11.0:.1}",
                                        y: "{(y - 3.0).max(8.0):.1}",
                                        text_anchor: "middle",
                                        class: "fill-muted-foreground text-[8px] font-medium tabular-nums",
                                        "{val_label}"
                                    }
                                }
                                text {
                                    x: "{x + 11.0:.1}",
                                    y: "70",
                                    text_anchor: "middle",
                                    class: if idx == 6 {
                                        "fill-foreground text-[9px] font-semibold"
                                    } else {
                                        "fill-muted-foreground text-[9px]"
                                    },
                                    "{bucket.day_label}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    fn mk(kind: Kind, ts: u64) -> nostr::event::Event {
        EventBuilder::new(kind, "hi")
            .custom_created_at(Timestamp::from(ts))
            .finalize(&Keys::generate())
            .unwrap()
    }

    #[test]
    fn summary_distinguishes_24h_and_7d_windows() {
        let now = 1_700_600_000u64;
        let items = vec![
            NotificationType::Reply(mk(Kind::TextNote, now - 3_600)),
            NotificationType::Reaction(mk(Kind::Reaction, now - 2 * 86_400)),
            NotificationType::Mention(mk(Kind::TextNote, now - 10 * 86_400)),
        ];

        let (sum_24h, buckets_24h) = compute_activity_summary(&items, None, now, 0, SummaryPeriod::Last24h);
        assert_eq!(sum_24h.replies, 1);
        assert_eq!(sum_24h.reactions, 0);
        assert_eq!(sum_24h.mentions, 0);
        assert_eq!(buckets_24h.len(), 7);
        assert_eq!(buckets_24h[6].day_label, "Today");

        let (sum_7d, _) = compute_activity_summary(&items, None, now, 0, SummaryPeriod::Last7d);
        assert_eq!(sum_7d.replies, 1);
        assert_eq!(sum_7d.reactions, 1);
        assert_eq!(sum_7d.mentions, 0, "10-day-old mention is outside 7d window");
    }
}
