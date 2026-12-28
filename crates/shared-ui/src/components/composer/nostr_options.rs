//! Shared composable Nostr publishing options toolbar & drawer.
//!
//! Surfaces NIP-36 Content Warnings, NIP-70 Protected Events (with live NIP-42
//! write-relay checking), NIP-57 Zap Splits (with cached profile search and
//! lightning-address hints), Zapraiser goals, NIP-37-backed Scheduled Posts,
//! Promote-to-Feed cross-posting, Write Relay transparency, and a raw Nostr tag
//! inspector — all in one DRY component.

use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, ClockIcon, CodeBracketIcon, EyeOffIcon, GlobeIcon, LockIcon,
    ShareNodesAltIcon, XIcon, ZapIcon,
};
use crate::stores::nostr_client::publish_options::PublishOptions;
use crate::stores::{profiles, relay};
use dioxus::prelude::*;

/// Feature capabilities enabled for a given composer's Nostr options bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NostrOptionsCaps {
    pub content_warning: bool,
    pub protected_event: bool,
    pub zap_splits: bool,
    pub zapraiser: bool,
    pub schedule: bool,
    pub promote_to_feed: bool,
    pub relay_inspector: bool,
    pub tag_inspector: bool,
}

impl NostrOptionsCaps {
    /// Media creators (Photos, Videos, Verts, Voice).
    pub const MEDIA: Self = Self {
        content_warning: true,
        protected_event: true,
        zap_splits: true,
        zapraiser: false,
        schedule: false,
        promote_to_feed: true,
        relay_inspector: true,
        tag_inspector: true,
    };

    /// Long-form / structured creators (Articles, Wiki, Recipes, Events, Streams).
    pub const LONGFORM: Self = Self {
        content_warning: true,
        protected_event: true,
        zap_splits: true,
        zapraiser: true,
        schedule: false,
        promote_to_feed: true,
        relay_inspector: true,
        tag_inspector: true,
    };

    /// Polls (NIP-88 & Zap Polls).
    pub const POLL: Self = Self {
        content_warning: true,
        protected_event: false,
        zap_splits: false,
        zapraiser: false,
        schedule: false,
        promote_to_feed: true,
        relay_inspector: true,
        tag_inspector: true,
    };

    /// Code hosting (NIP-34 Repos/Issues/PRs, Discussions, NIP-C0 Snippets).
    #[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
    pub const CODE: Self = Self {
        content_warning: true,
        protected_event: true,
        zap_splits: true,
        zapraiser: false,
        schedule: false,
        promote_to_feed: false,
        relay_inspector: true,
        tag_inspector: true,
    };
}

/// Minimum lead time in seconds when selecting a custom scheduled timestamp.
pub const MIN_CUSTOM_SCHEDULE_LEAD_SECS: u64 = 60;

/// Target publish schedule for a composer note or post.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScheduleTarget {
    #[default]
    Now,
    RelativeMins(u64),
    /// Unix epoch seconds (`0` represents an incomplete/invalid custom picker value
    /// while custom mode remains active).
    AtTimestamp(u64),
}

impl ScheduleTarget {
    pub fn is_scheduled(&self) -> bool {
        match self {
            Self::Now => false,
            Self::RelativeMins(mins) => *mins > 0,
            Self::AtTimestamp(_) => true,
        }
    }

    pub fn resolve_publish_at(&self, now_secs: u64) -> Result<Option<u64>, &'static str> {
        match self {
            Self::Now | Self::RelativeMins(0) => Ok(None),
            Self::RelativeMins(mins) => Ok(Some(now_secs.saturating_add(mins.saturating_mul(60)))),
            Self::AtTimestamp(0) => Err("Choose a valid date and time."),
            Self::AtTimestamp(ts) => {
                if *ts > now_secs.saturating_add(MIN_CUSTOM_SCHEDULE_LEAD_SECS) {
                    Ok(Some(*ts))
                } else {
                    Err("Scheduled time must be more than 1 minute in the future.")
                }
            }
        }
    }

    pub fn short_badge_label(&self) -> Option<String> {
        match self {
            Self::Now | Self::RelativeMins(0) => None,
            Self::RelativeMins(mins) => Some(format_relative_delay_short(*mins)),
            Self::AtTimestamp(0) => Some("Custom".to_string()),
            Self::AtTimestamp(ts) => Some(format_schedule_local_short(*ts)),
        }
    }

    pub fn submit_label(&self, default_label: &str) -> String {
        match self.short_badge_label() {
            Some(badge) => format!("Schedule ({badge})"),
            None => default_label.to_string(),
        }
    }
}

pub fn local_schedule_tz() -> &'static str {
    crate::platform::timezone::local_iana_timezone().unwrap_or("UTC")
}

pub fn format_relative_delay_short(mins: u64) -> String {
    if mins >= 60 && mins.is_multiple_of(60) {
        format!("+{}h", mins / 60)
    } else {
        format!("+{mins}m")
    }
}

const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn format_schedule_local_in_tz(ts_secs: u64, tz: &str) -> String {
    if let Ok(ts_i64) = i64::try_from(ts_secs)
        && let Some(parts) = crate::platform::timezone::zoned_parts_from_utc(ts_i64, tz)
    {
        let month = SHORT_MONTHS
            .get(parts.month.saturating_sub(1) as usize)
            .copied()
            .unwrap_or("???");
        if parts.tz_abbr.is_empty() {
            return format!("{month} {}, {:02}:{:02}", parts.day, parts.hour, parts.minute);
        }
        return format!(
            "{month} {}, {:02}:{:02} {}",
            parts.day, parts.hour, parts.minute, parts.tz_abbr
        );
    }
    format!("ts:{ts_secs}")
}

pub fn format_schedule_local_short(ts_secs: u64) -> String {
    format_schedule_local_in_tz(ts_secs, local_schedule_tz())
}

pub fn format_schedule_min_date(now_secs: u64, tz: &str) -> String {
    if let Ok(ts_i64) = i64::try_from(now_secs)
        && let Some(parts) = crate::platform::timezone::zoned_parts_from_utc(ts_i64, tz)
    {
        return format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day);
    }
    String::new()
}

pub fn default_custom_schedule_inputs(now_secs: u64, tz: &str) -> (String, String, u64) {
    // Default custom schedule to +1 hour, rounded up to the next 5-minute mark.
    let target = now_secs.saturating_add(3600);
    let rounded = target.div_ceil(300).saturating_mul(300);
    if let Ok(ts_i64) = i64::try_from(rounded)
        && let Some(parts) = crate::platform::timezone::zoned_parts_from_utc(ts_i64, tz)
    {
        return (
            format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day),
            format!("{:02}:{:02}", parts.hour, parts.minute),
            rounded,
        );
    }
    (String::new(), String::new(), rounded)
}

pub fn parse_custom_schedule_inputs(
    date_str: &str,
    time_str: &str,
    tz: &str,
    now_secs: u64,
) -> Result<u64, &'static str> {
    let mut date_parts = date_str.trim().split('-');
    let year: i32 = date_parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("Choose a valid date and time.")?;
    let month: u32 = date_parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("Choose a valid date and time.")?;
    let day: u32 = date_parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("Choose a valid date and time.")?;
    if date_parts.next().is_some() {
        return Err("Choose a valid date and time.");
    }

    let mut time_parts = time_str.trim().split(':');
    let hour: u32 = time_parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("Choose a valid date and time.")?;
    let minute: u32 = time_parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("Choose a valid date and time.")?;
    let second: u32 = match time_parts.next() {
        Some(s) => s.parse().map_err(|_| "Choose a valid date and time.")?,
        None => 0,
    };
    if time_parts.next().is_some() {
        return Err("Choose a valid date and time.");
    }

    let ts_i64 = crate::platform::timezone::wall_clock_to_utc_secs(
        year, month, day, hour, minute, second, tz,
    )
    .ok_or("Choose a valid date and time.")?;
    let ts = u64::try_from(ts_i64).map_err(|_| "Choose a valid date and time.")?;
    if ts <= now_secs.saturating_add(MIN_CUSTOM_SCHEDULE_LEAD_SECS) {
        return Err("Scheduled time must be more than 1 minute in the future.");
    }
    Ok(ts)
}

/// Human-friendly relative countdown for a scheduled publish timestamp.
pub fn format_future_countdown(publish_at_secs: u64, now_secs: u64) -> String {
    if publish_at_secs <= now_secs {
        return "due now".to_string();
    }
    let delta = publish_at_secs - now_secs;
    if delta < 60 {
        return "in <1m".to_string();
    }
    let total_mins = delta / 60;
    let days = total_mins / (60 * 24);
    let hours = (total_mins % (60 * 24)) / 60;
    let mins = total_mins % 60;
    if days > 0 {
        if hours > 0 {
            format!("in {days}d {hours}h")
        } else {
            format!("in {days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("in {hours}h {mins}m")
        } else {
            format!("in {hours}h")
        }
    } else {
        format!("in {mins}m")
    }
}

/// Reusable schedule preset pills + split date/time custom picker.
///
/// Uses separate `<input type="date">` and `<input type="time">` controls so
/// WebKitGTK, Android WebView, and desktop browsers all present a consistent picker.
#[component]
pub fn SchedulePickerControls(
    target: ScheduleTarget,
    on_change: EventHandler<ScheduleTarget>,
    #[props(default = false)] disabled: bool,
    #[props(default = false)] compact: bool,
) -> Element {
    let tz = local_schedule_tz();
    let mut date_input = use_signal(String::new);
    let mut time_input = use_signal(String::new);
    let mut validation_error = use_signal(|| None::<String>);

    let is_custom = matches!(target, ScheduleTarget::AtTimestamp(_));
    let min_date = format_schedule_min_date(crate::platform::timestamp::now_secs(), tz);

    // Sync local date/time input fields when switching into a valid AtTimestamp externally.
    use_effect(use_reactive!(|target| {
        if let ScheduleTarget::AtTimestamp(ts) = target {
            if ts > 0
                && date_input.peek().is_empty()
                && time_input.peek().is_empty()
                && let Ok(ts_i64) = i64::try_from(ts)
                && let Some(parts) = crate::platform::timezone::zoned_parts_from_utc(ts_i64, tz)
            {
                date_input.set(format!(
                    "{:04}-{:02}-{:02}",
                    parts.year, parts.month, parts.day
                ));
                time_input.set(format!("{:02}:{:02}", parts.hour, parts.minute));
            }
        } else {
            validation_error.set(None);
        }
    }));

    let mut apply_custom = move |date_val: String, time_val: String| {
        let now = crate::platform::timestamp::now_secs();
        match parse_custom_schedule_inputs(&date_val, &time_val, tz, now) {
            Ok(ts) => {
                validation_error.set(None);
                on_change.call(ScheduleTarget::AtTimestamp(ts));
            }
            Err(msg) => {
                validation_error.set(Some(msg.to_string()));
                on_change.call(ScheduleTarget::AtTimestamp(0));
            }
        }
    };

    let pill_pad = if compact {
        "px-2.5 py-1 rounded-lg text-xs"
    } else {
        "px-3 py-1.5 rounded-xl text-xs"
    };

    let presets: [(ScheduleTarget, &str); 5] = if compact {
        [
            (ScheduleTarget::Now, "Now"),
            (ScheduleTarget::RelativeMins(15), "+15m"),
            (ScheduleTarget::RelativeMins(60), "+1h"),
            (ScheduleTarget::RelativeMins(360), "+6h"),
            (ScheduleTarget::RelativeMins(1440), "+24h"),
        ]
    } else {
        [
            (ScheduleTarget::Now, "Publish now"),
            (ScheduleTarget::RelativeMins(15), "In 15m"),
            (ScheduleTarget::RelativeMins(60), "In 1h"),
            (ScheduleTarget::RelativeMins(360), "In 6h"),
            (ScheduleTarget::RelativeMins(1440), "In 24h"),
        ]
    };

    rsx! {
        div { class: "space-y-2",
            div { class: "flex flex-wrap gap-1.5",
                for (idx, (preset, label)) in presets.into_iter().enumerate() {
                    button {
                        key: "sched-preset-{idx}",
                        r#type: "button",
                        disabled,
                        class: if target == preset {
                            format!("{pill_pad} font-semibold bg-blue-500 text-white transition cursor-pointer")
                        } else {
                            format!("{pill_pad} font-medium bg-card hover:bg-accent border border-border text-foreground transition cursor-pointer")
                        },
                        onclick: move |_| {
                            validation_error.set(None);
                            on_change.call(preset);
                        },
                        "{label}"
                    }
                }
                button {
                    key: "sched-custom",
                    r#type: "button",
                    disabled,
                    class: if is_custom {
                        format!("{pill_pad} font-semibold bg-blue-500 text-white transition cursor-pointer")
                    } else {
                        format!("{pill_pad} font-medium bg-card hover:bg-accent border border-border text-foreground transition cursor-pointer")
                    },
                    onclick: move |_| {
                        if !is_custom {
                            let (d, t, ts) = default_custom_schedule_inputs(
                                crate::platform::timestamp::now_secs(),
                                tz,
                            );
                            date_input.set(d);
                            time_input.set(t);
                            validation_error.set(None);
                            on_change.call(ScheduleTarget::AtTimestamp(ts));
                        }
                    },
                    "Custom…"
                }
            }
            if is_custom {
                div { class: "space-y-1.5 pt-1",
                    div { class: "flex flex-wrap items-center gap-2",
                        input {
                            r#type: "date",
                            aria_label: "Scheduled publish date",
                            disabled,
                            min: "{min_date}",
                            value: "{date_input}",
                            class: "px-2.5 py-1.5 text-xs rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            oninput: move |e| {
                                let next_date = e.value();
                                date_input.set(next_date.clone());
                                let cur_time = time_input.peek().clone();
                                apply_custom(next_date, cur_time);
                            },
                        }
                        input {
                            r#type: "time",
                            aria_label: "Scheduled publish time",
                            disabled,
                            value: "{time_input}",
                            class: "px-2.5 py-1.5 text-xs rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            oninput: move |e| {
                                let next_time = e.value();
                                time_input.set(next_time.clone());
                                let cur_date = date_input.peek().clone();
                                apply_custom(cur_date, next_time);
                            },
                        }
                        span { class: "text-[11px] text-muted-foreground",
                            "Local time ({tz})"
                        }
                    }
                    if let Some(ref err) = *validation_error.read() {
                        p {
                            role: "alert",
                            class: "text-[11px] text-destructive font-medium",
                            "{err}"
                        }
                    } else if let ScheduleTarget::AtTimestamp(ts) = target {
                        if ts > 0 {
                            p { class: "text-[11px] text-muted-foreground",
                                "Will publish on {format_schedule_local_in_tz(ts, tz)} ({format_future_countdown(ts, crate::platform::timestamp::now_secs())})"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Reactive state bundle owned by a composer and passed to [`NostrPublishOptionsBar`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NostrOptionsState {
    pub is_sensitive: bool,
    pub sensitive_reason: String,
    pub is_protected: bool,
    pub zap_splits: Vec<(String, u64)>,
    pub zapraiser_sats: String,
    pub schedule_target: ScheduleTarget,
    pub promote_to_feed: bool,
}

impl NostrOptionsState {
    /// Convert UI state into backend [`PublishOptions`].
    pub fn to_publish_options(&self) -> PublishOptions {
        let content_warning = if self.is_sensitive {
            Some(self.sensitive_reason.trim().to_string())
        } else {
            None
        };
        let zapraiser_sats = self
            .zapraiser_sats
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&s| s > 0);
        PublishOptions {
            content_warning,
            is_protected: self.is_protected,
            zap_splits: self.zap_splits.clone(),
            zapraiser_sats,
            target_relays: Vec::new(),
            promote_to_feed: self.promote_to_feed,
            extra_tags: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivePanel {
    None,
    ContentWarning,
    Zaps,
    Schedule,
    Relays,
    RawTags,
}

/// Compact Nostr power-user options strip + expandable drawer.
#[component]
pub fn NostrPublishOptionsBar(
    mut state: Signal<NostrOptionsState>,
    caps: NostrOptionsCaps,
    /// Optional event kind number shown in the Raw Tags inspector.
    #[props(default = 1)]
    event_kind: u16,
    /// Optional preview tags from the composer (hashtags, imeta, title, etc.)
    /// combined with option tags inside the Raw Tags inspector.
    #[props(default)]
    preview_tags: Vec<Vec<String>>,
    #[props(default = false)] disabled: bool,
) -> Element {
    let mut panel = use_signal(|| ActivePanel::None);
    let mut show_nip42_warning = use_signal(|| false);
    let mut split_query = use_signal(String::new);
    let mut split_weight = use_signal(|| "1".to_string());
    let mut split_error = use_signal(|| None::<String>);

    let snap = state.read().clone();
    let active_panel = *panel.read();
    let write_relays = relay::nip65::get_write_relays();
    let write_relay_count = write_relays.len();

    let mut toggle_panel = move |target: ActivePanel| {
        let cur = *panel.peek();
        panel.set(if cur == target {
            ActivePanel::None
        } else {
            target
        });
    };

    let zap_active = !snap.zap_splits.is_empty()
        || snap
            .zapraiser_sats
            .trim()
            .parse::<u64>()
            .is_ok_and(|s| s > 0);

    // Lightweight cached-profile matches for Zap Split quick-pick
    let query_text = split_query.read().trim().to_lowercase();
    let profile_matches: Vec<(String, String, Option<String>, bool)> =
        if active_panel == ActivePanel::Zaps && query_text.len() >= 2 && !query_text.starts_with("npub1")
        {
            profiles::search_cached_profiles(&query_text, 5)
                .into_iter()
                .map(|p| {
                    let name = p
                        .display_name
                        .clone()
                        .or_else(|| p.name.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| crate::utils::truncate_pubkey(&p.pubkey));
                    let has_ln = p
                        .lud16
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                        || p.lud06.as_deref().is_some_and(|s| !s.trim().is_empty());
                    (p.pubkey, name, p.nip05, has_ln)
                })
                .collect()
        } else {
            Vec::new()
        };

    let mut add_split_pubkey = move |pk_hex: String| {
        let weight = split_weight
            .peek()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&w| w > 0)
            .unwrap_or(1);
        let mut st = state.write();
        if let Some(existing) = st.zap_splits.iter_mut().find(|(p, _)| *p == pk_hex) {
            existing.1 = existing.1.saturating_add(weight);
        } else {
            st.zap_splits.push((pk_hex, weight));
        }
        drop(st);
        split_query.set(String::new());
        split_weight.set("1".to_string());
        split_error.set(None);
    };

    rsx! {
        div { class: "space-y-2.5",
            // Quiet pill bar: minimal at rest, tinted when active
            div { class: "flex flex-wrap items-center gap-1.5",
                if caps.content_warning {
                    button {
                        r#type: "button",
                        disabled,
                        class: if snap.is_sensitive {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30 transition cursor-pointer"
                        } else if active_panel == ActivePanel::ContentWarning {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            if !state.peek().is_sensitive {
                                state.write().is_sensitive = true;
                                panel.set(ActivePanel::ContentWarning);
                            } else {
                                toggle_panel(ActivePanel::ContentWarning);
                            }
                        },
                        EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.is_sensitive { "CW active" } else { "CW" }
                    }
                }

                if caps.protected_event {
                    button {
                        r#type: "button",
                        disabled,
                        title: "Protected event (NIP-70): prevents third-party rebroadcast",
                        class: if snap.is_protected {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !state.peek().is_protected;
                            state.write().is_protected = next;
                            if next {
                                spawn(async move {
                                    let has_nip42 = crate::utils::relay::check_nip42_support().await;
                                    show_nip42_warning.set(!has_nip42);
                                });
                            } else {
                                show_nip42_warning.set(false);
                            }
                        },
                        LockIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.is_protected { "NIP-70 Protected" } else { "Protect" }
                    }
                }

                if caps.zap_splits || caps.zapraiser {
                    button {
                        r#type: "button",
                        disabled,
                        class: if zap_active {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30 transition cursor-pointer"
                        } else if active_panel == ActivePanel::Zaps {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::Zaps),
                        ZapIcon { class: "w-3.5 h-3.5".to_string() }
                        if !snap.zap_splits.is_empty() {
                            "Splits ({snap.zap_splits.len()})"
                        } else if caps.zapraiser && !snap.zapraiser_sats.trim().is_empty() {
                            "Goal: {snap.zapraiser_sats} sats"
                        } else if caps.zapraiser {
                            "Zap Splits & Goal"
                        } else {
                            "Zap Splits"
                        }
                    }
                }

                if caps.schedule {
                    button {
                        r#type: "button",
                        disabled,
                        class: if snap.schedule_target.is_scheduled() {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                        } else if active_panel == ActivePanel::Schedule {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::Schedule),
                        ClockIcon { class: "w-3.5 h-3.5".to_string() }
                        if let Some(badge) = snap.schedule_target.short_badge_label() {
                            "{badge}"
                        } else {
                            "Schedule"
                        }
                    }
                }

                if caps.promote_to_feed {
                    button {
                        r#type: "button",
                        disabled,
                        title: "Also publish a Kind 1 note announcing this post to followers",
                        class: if snap.promote_to_feed {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !state.peek().promote_to_feed;
                            state.write().promote_to_feed = next;
                        },
                        ShareNodesAltIcon { class: "w-3.5 h-3.5".to_string() }
                        if snap.promote_to_feed { "Announcing to feed" } else { "Announce to feed" }
                    }
                }

                if caps.relay_inspector {
                    button {
                        r#type: "button",
                        class: if active_panel == ActivePanel::Relays {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::Relays),
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        "{write_relay_count} write relays"
                    }
                }

                if caps.tag_inspector {
                    button {
                        r#type: "button",
                        class: if active_panel == ActivePanel::RawTags {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-accent text-foreground border border-border transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer"
                        },
                        onclick: move |_| toggle_panel(ActivePanel::RawTags),
                        CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                        "Tags"
                    }
                }
            }

            if *show_nip42_warning.read() && snap.is_protected {
                div { class: "px-3 py-2 text-xs rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-600 dark:text-amber-400 flex items-center gap-2",
                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    "None of your write relays advertise NIP-42 support. Protected events may be rejected."
                }
            }

            // Expandable detail tray for the active Nostr option
            match active_panel {
                ActivePanel::None => rsx! {},
                ActivePanel::ContentWarning => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2.5",
                        div { class: "flex items-center justify-between",
                            span { class: "text-xs font-semibold text-foreground", "Content Warning (NIP-36)" }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-destructive hover:underline cursor-pointer",
                                onclick: move |_| {
                                    let mut st = state.write();
                                    st.is_sensitive = false;
                                    st.sensitive_reason.clear();
                                    drop(st);
                                    panel.set(ActivePanel::None);
                                },
                                "Remove CW"
                            }
                        }
                        input {
                            r#type: "text",
                            disabled,
                            value: "{snap.sensitive_reason}",
                            placeholder: "Reason (optional, e.g. Spoilers, NSFW, Flashing lights)",
                            class: "w-full px-3 py-2 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            oninput: move |e| {
                                state.write().sensitive_reason = e.value();
                            },
                        }
                    }
                },
                ActivePanel::Zaps => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-3.5",
                        if caps.zapraiser {
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between",
                                    span { class: "text-xs font-semibold text-foreground", "Zapraiser Goal (sats)" }
                                    if !snap.zapraiser_sats.is_empty() {
                                        button {
                                            r#type: "button",
                                            class: "text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| state.write().zapraiser_sats.clear(),
                                            "Clear"
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    input {
                                        r#type: "number",
                                        min: "0",
                                        disabled,
                                        placeholder: "Target sats (optional)",
                                        value: "{snap.zapraiser_sats}",
                                        class: "flex-1 min-w-[140px] px-3 py-1.5 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        oninput: move |e| state.write().zapraiser_sats = e.value(),
                                    }
                                    for preset in [1_000u64, 5_000, 21_000, 100_000] {
                                        button {
                                            key: "zr-{preset}",
                                            r#type: "button",
                                            disabled,
                                            class: "px-2.5 py-1.5 rounded-xl text-xs font-medium bg-card hover:bg-accent border border-border text-foreground transition cursor-pointer",
                                            onclick: move |_| state.write().zapraiser_sats = preset.to_string(),
                                            "{preset / 1000}k"
                                        }
                                    }
                                }
                            }
                        }
                        if caps.zap_splits {
                            div { class: "space-y-2",
                                span { class: "text-xs font-semibold text-foreground block",
                                    "Zap Splits (NIP-57)"
                                }
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    input {
                                        r#type: "text",
                                        disabled,
                                        placeholder: "Search cached name or paste npub1… / hex",
                                        value: "{split_query}",
                                        class: "flex-1 min-w-[180px] px-3 py-1.5 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        oninput: move |e| {
                                            split_query.set(e.value());
                                            split_error.set(None);
                                        },
                                    }
                                    input {
                                        r#type: "number",
                                        min: "1",
                                        disabled,
                                        title: "Relative split weight",
                                        value: "{split_weight}",
                                        class: "w-16 px-2.5 py-1.5 text-sm rounded-xl bg-background border border-border text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        oninput: move |e| split_weight.set(e.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        disabled,
                                        class: "px-3 py-1.5 rounded-xl text-xs font-semibold bg-blue-500 hover:bg-blue-600 text-white transition cursor-pointer",
                                        onclick: move |_| {
                                            let raw = split_query.peek().trim().to_string();
                                            match nostr::key::PublicKey::parse(&raw) {
                                                Ok(pk) => add_split_pubkey(pk.to_hex()),
                                                Err(_) => split_error.set(Some(
                                                    "Select a profile match or paste a valid npub1… / 64-char hex pubkey."
                                                        .to_string(),
                                                )),
                                            }
                                        },
                                        "+ Add"
                                    }
                                }
                                if !profile_matches.is_empty() {
                                    div { class: "rounded-xl border border-border bg-card divide-y divide-border overflow-hidden",
                                        for (pk_hex, name, nip05, has_ln) in profile_matches {
                                            {
                                                let pk_click = pk_hex.clone();
                                                rsx! {
                                                    button {
                                                        key: "spl-match-{pk_hex}",
                                                        r#type: "button",
                                                        class: "w-full px-3 py-2 text-left hover:bg-accent transition flex items-center justify-between gap-2 text-xs cursor-pointer",
                                                        onclick: move |_| add_split_pubkey(pk_click.clone()),
                                                        div { class: "min-w-0",
                                                            div { class: "font-medium text-foreground truncate", "{name}" }
                                                            if let Some(ref handle) = nip05 {
                                                                div { class: "text-[11px] text-muted-foreground truncate", "{handle}" }
                                                            }
                                                        }
                                                        if !has_ln {
                                                            span { class: "text-[11px] text-amber-500 shrink-0", "No LN address" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(ref err) = *split_error.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                                {
                                    let total_w: u64 = snap
                                        .zap_splits
                                        .iter()
                                        .map(|(_, w)| *w)
                                        .sum::<u64>()
                                        .max(1);
                                    let chips: Vec<(usize, String, String, u64, bool)> = snap
                                        .zap_splits
                                        .iter()
                                        .enumerate()
                                        .map(|(idx, (pk_hex, w))| {
                                            let pct = ((*w as f64 / total_w as f64) * 100.0).round() as u64;
                                            let prof = profiles::get_profile(pk_hex);
                                            let label = prof
                                                .as_ref()
                                                .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| crate::utils::truncate_pubkey(pk_hex));
                                            let missing_ln = prof.as_ref().is_some_and(|p| {
                                                p.lud16.as_deref().is_none_or(|s| s.trim().is_empty())
                                                    && p.lud06.as_deref().is_none_or(|s| s.trim().is_empty())
                                            });
                                            (idx, pk_hex.clone(), label, pct, missing_ln)
                                        })
                                        .collect();
                                    if !chips.is_empty() {
                                        rsx! {
                                            div { class: "flex flex-wrap gap-1.5 pt-1",
                                                for (idx, pk_hex, label, pct, missing_ln) in chips {
                                                    span {
                                                        key: "split-chip-{pk_hex}-{idx}",
                                                        class: "inline-flex items-center gap-1.5 pl-2.5 pr-1.5 py-1 rounded-full bg-card border border-border text-xs text-foreground",
                                                        span { "{label} · {pct}%" }
                                                        if missing_ln {
                                                            span {
                                                                class: "text-amber-500",
                                                                title: "No Lightning address found on profile",
                                                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Remove split",
                                                            class: "p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut st = state.write();
                                                                if idx < st.zap_splits.len() {
                                                                    st.zap_splits.remove(idx);
                                                                }
                                                            },
                                                            XIcon { class: "w-3 h-3".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                            }
                        }
                    }
                },
                ActivePanel::Schedule => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2.5",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground", "Schedule Publish" }
                            span { class: "text-[11px] text-muted-foreground", "Backed up as encrypted NIP-37 draft" }
                        }
                        SchedulePickerControls {
                            target: snap.schedule_target,
                            disabled,
                            on_change: move |next: ScheduleTarget| {
                                state.write().schedule_target = next;
                            },
                        }
                    }
                },
                ActivePanel::Relays => rsx! {
                    div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "Write Relays ({write_relay_count})"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "Outbox gossip propagates to mentioned users"
                            }
                        }
                        if write_relays.is_empty() {
                            p { class: "text-xs text-muted-foreground",
                                "No write relays configured yet — events will queue until relays connect."
                            }
                        } else {
                            div { class: "flex flex-wrap gap-1.5",
                                for url in write_relays.iter() {
                                    {
                                        let host = url
                                            .trim_start_matches("wss://")
                                            .trim_start_matches("ws://")
                                            .trim_end_matches('/');
                                        rsx! {
                                            span {
                                                key: "wr-{url}",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-card border border-border text-[11px] font-mono text-foreground",
                                                CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                                                "{host}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                ActivePanel::RawTags => {
                    let mut all_tags = preview_tags.clone();
                    all_tags.extend(snap.to_publish_options().to_raw_tags());
                    rsx! {
                        div { class: "p-3.5 rounded-2xl border border-border bg-muted/35 space-y-2",
                            div { class: "flex items-center justify-between",
                                span { class: "text-xs font-semibold text-foreground",
                                    "Nostr Event Preview · Kind {event_kind}"
                                }
                                span { class: "text-[11px] text-muted-foreground font-mono",
                                    "{all_tags.len()} tag(s)"
                                }
                            }
                            if all_tags.is_empty() {
                                p { class: "text-xs text-muted-foreground",
                                    "No explicit tags yet — mentions, quotes, and imeta are extracted automatically on sign."
                                }
                            } else {
                                div { class: "space-y-1 max-h-40 overflow-y-auto scrollbar-styled font-mono text-[11px]",
                                    for (i, t) in all_tags.iter().enumerate() {
                                        div {
                                            key: "tag-prev-{i}",
                                            class: "px-2.5 py-1 rounded-lg bg-card border border-border/70 text-foreground break-all",
                                            {serde_json::to_string(t).unwrap_or_default()}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_target_resolves_presets_and_validates_custom_timestamps() {
        let now = 1_780_000_000u64;
        assert_eq!(ScheduleTarget::Now.resolve_publish_at(now), Ok(None));
        assert_eq!(
            ScheduleTarget::RelativeMins(15).resolve_publish_at(now),
            Ok(Some(now + 900))
        );
        assert!(ScheduleTarget::AtTimestamp(0).resolve_publish_at(now).is_err());
        assert!(ScheduleTarget::AtTimestamp(now + 60)
            .resolve_publish_at(now)
            .is_err());
        assert_eq!(
            ScheduleTarget::AtTimestamp(now + 61).resolve_publish_at(now),
            Ok(Some(now + 61))
        );
    }

    #[test]
    fn parse_custom_schedule_inputs_handles_timezone_and_past_rejection() {
        // 2026-06-15 12:00 America/New_York == 2026-06-15 16:00 UTC (1781539200)
        let now = 1_781_535_000u64;
        let ts = parse_custom_schedule_inputs("2026-06-15", "12:00", "America/New_York", now)
            .expect("future local datetime should parse");
        assert_eq!(ts, 1_781_539_200);

        // Past or <= 60s lead time rejected
        assert!(
            parse_custom_schedule_inputs("2026-06-15", "12:00", "America/New_York", ts).is_err()
        );
        assert!(
            parse_custom_schedule_inputs("2026-06-15", "12:00", "America/New_York", ts - 60)
                .is_err()
        );
        assert!(parse_custom_schedule_inputs("bad-date", "12:00", "UTC", now).is_err());
        assert!(parse_custom_schedule_inputs("2026-06-15", "", "UTC", now).is_err());
    }

    #[test]
    fn default_custom_schedule_rounds_up_to_five_minute_boundary() {
        let now = 1_781_539_201u64; // 16:00:01 UTC
        let (date, time, ts) = default_custom_schedule_inputs(now, "UTC");
        assert_eq!(date, "2026-06-15");
        assert_eq!(time, "17:05");
        assert_eq!(ts % 300, 0);
        assert!(ts > now + MIN_CUSTOM_SCHEDULE_LEAD_SECS);
    }

    #[test]
    fn format_future_countdown_and_local_label() {
        assert_eq!(format_future_countdown(100, 100), "due now");
        assert_eq!(format_future_countdown(145, 100), "in <1m");
        assert_eq!(format_future_countdown(100 + 900, 100), "in 15m");
        assert_eq!(format_future_countdown(100 + 3600 + 900, 100), "in 1h 15m");
        assert_eq!(format_future_countdown(100 + 86400 * 2 + 7200, 100), "in 2d 2h");
        let label = format_schedule_local_in_tz(1_781_539_200, "UTC");
        assert!(label.contains("Jun 15, 16:00"), "unexpected label: {label}");
    }
}
