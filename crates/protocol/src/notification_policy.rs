//! Pure, runtime-free notification alert policy, suppression pipeline, and
//! local-calendar day/hour helpers shared across Web, Desktop, and Android.
//!
//! Checks are ordered so security and moderation filters run BEFORE any banner
//! text is formatted or logged, and cheapest checks short-circuit first.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Default cold-boot freshness cutoff: ignore historical events older than 30s
/// relative to wall clock when firing live OS alerts.
pub const DEFAULT_COLD_BOOT_FRESHNESS_SECS: u64 = 30;
/// Deduplication window for repeated alerts on the same `(category, target)`.
pub const DEFAULT_DEDUPE_WINDOW_SECS: u64 = 30;
/// Retention horizon for pruning the in-memory dedupe map.
pub const DEFAULT_DEDUPE_MEMORY_SECS: u64 = 300;
/// Maximum entries kept in the dedupe map before forced pruning.
const MAX_DEDUPE_ENTRIES: usize = 512;

/// Audience scope for both the `/notifications` feed and OS alert delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationAudience {
    /// Show/alert for everyone (subject to blocks, mutes, and anti-spam).
    #[default]
    Everyone,
    /// Show/alert only for follows and accounts within the user's Web of Trust.
    Wot,
    /// Show/alert only for direct follows (and self-initiated threads).
    Following,
}

impl NotificationAudience {
    pub const ALL: &'static [Self] = &[Self::Everyone, Self::Wot, Self::Following];

    pub fn label(self) -> &'static str {
        match self {
            Self::Everyone => "Everyone",
            Self::Wot => "Web of Trust",
            Self::Following => "Following",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Everyone => "All",
            Self::Wot => "WoT",
            Self::Following => "Following",
        }
    }
}

/// Logical category of an OS / browser notification candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertCategory {
    Reply,
    Mention,
    Zap,
    DirectMessage,
    Calendar,
    Trade,
    Reaction,
    Repost,
}

impl AlertCategory {
    pub fn key(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Mention => "mention",
            Self::Zap => "zap",
            Self::DirectMessage => "dm",
            Self::Calendar => "calendar",
            Self::Trade => "trade",
            Self::Reaction => "reaction",
            Self::Repost => "repost",
        }
    }
}

/// Snapshot of user notification policy evaluated by [`NotificationSuppressionTracker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationPolicyConfig {
    /// Device-local master toggle for OS alerts on this device.
    pub os_alerts_enabled: bool,
    pub alert_replies: bool,
    pub alert_mentions: bool,
    pub alert_zaps: bool,
    pub alert_dms: bool,
    pub alert_calendar: bool,
    pub alert_trades: bool,
    pub alert_reactions: bool,
    pub alert_reposts: bool,
    pub alert_audience: NotificationAudience,
    /// When true, verified zaps meeting `min_zap_sats_alert` bypass the WoT/Following gate.
    pub alert_zap_exempt: bool,
    /// Minimum satoshis required for a zap to fire an OS alert (`0` = any zap).
    pub min_zap_sats_alert: u64,
    pub quiet_hours_enabled: bool,
    /// Local hour (`0..=23`) when quiet hours begin.
    pub quiet_hours_start: u8,
    /// Local hour (`0..=23`) when quiet hours end.
    pub quiet_hours_end: u8,
    /// Mask sender names, message bodies, and satoshi/fiat amounts on OS banners.
    pub hide_os_previews: bool,
}

impl Default for NotificationPolicyConfig {
    fn default() -> Self {
        Self {
            os_alerts_enabled: true,
            alert_replies: true,
            alert_mentions: true,
            alert_zaps: true,
            alert_dms: true,
            alert_calendar: true,
            alert_trades: true,
            alert_reactions: false,
            alert_reposts: false,
            alert_audience: NotificationAudience::Everyone,
            alert_zap_exempt: true,
            min_zap_sats_alert: 0,
            quiet_hours_enabled: false,
            quiet_hours_start: 22,
            quiet_hours_end: 7,
            hide_os_previews: false,
        }
    }
}

impl NotificationPolicyConfig {
    pub fn category_enabled(&self, category: AlertCategory) -> bool {
        match category {
            AlertCategory::Reply => self.alert_replies,
            AlertCategory::Mention => self.alert_mentions,
            AlertCategory::Zap => self.alert_zaps,
            AlertCategory::DirectMessage => self.alert_dms,
            AlertCategory::Calendar => self.alert_calendar,
            AlertCategory::Trade => self.alert_trades,
            AlertCategory::Reaction => self.alert_reactions,
            AlertCategory::Repost => self.alert_reposts,
        }
    }
}

/// Candidate event evaluated before sending an OS notification.
#[derive(Clone, Debug)]
pub struct AlertCandidate<'a> {
    pub category: AlertCategory,
    pub event_id: &'a str,
    pub target_id: Option<&'a str>,
    pub created_at_secs: u64,
    pub zap_sats: Option<u64>,
    pub is_self_authored: bool,
    /// True if author is blocked, target/post is muted, or content matches a hidden word / spam rule.
    pub is_blocked_or_muted: bool,
    pub is_following_author: bool,
    pub is_wot_trusted_author: bool,
    pub wot_active: bool,
    /// Skip cold-boot freshness checks (used for local reminders or explicit test alerts).
    pub skip_freshness_gate: bool,
}

/// Reason an OS notification candidate was suppressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuppressReason {
    SelfAuthored,
    BlockedOrMuted,
    MasterDisabled,
    CategoryDisabled,
    BelowMinZapSats,
    OutsideAudience,
    QuietHours,
    StaleColdBoot,
    DuplicateWindow,
}

/// Outcome of evaluating an [`AlertCandidate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertDecision {
    Allow { redacted: bool },
    Suppress(SuppressReason),
}

impl AlertDecision {
    pub fn is_allowed(self) -> bool {
        matches!(self, Self::Allow { .. })
    }
}

/// True when `local_hour` (`0..=23`) falls inside `[start, end)` with wrap-around
/// support across midnight (e.g., `22..7` covers 22, 23, 0, 1, 2, 3, 4, 5, 6).
/// When `start == end`, quiet hours cover all 24 hours.
pub fn is_quiet_hour(local_hour: u8, start: u8, end: u8) -> bool {
    let h = local_hour % 24;
    let s = start % 24;
    let e = end % 24;
    if s == e {
        return true;
    }
    if s < e {
        h >= s && h < e
    } else {
        h >= s || h < e
    }
}

/// Compute local hour (`0..=23`) from a Unix timestamp and timezone offset in seconds east of UTC.
pub fn local_hour_from_offset(now_secs: u64, tz_offset_secs: i32) -> u8 {
    let local = (now_secs as i64).saturating_add(i64::from(tz_offset_secs));
    let secs_in_day = local.rem_euclid(86_400);
    (secs_in_day / 3_600) as u8
}

/// Compute local calendar day index (`floor((ts + tz_offset) / 86400)`) so day
/// buckets align to the viewer's local midnight rather than UTC midnight.
pub fn local_epoch_day(ts_secs: u64, tz_offset_secs: i32) -> i64 {
    let local = (ts_secs as i64).saturating_add(i64::from(tz_offset_secs));
    local.div_euclid(86_400)
}

/// Generic lock-screen-safe title/body pair when `hide_os_previews` is active.
pub fn redacted_banner(category: AlertCategory) -> (&'static str, &'static str) {
    match category {
        AlertCategory::Reply => ("New reply", "Open nostr.blue to view"),
        AlertCategory::Mention => ("New mention", "Open nostr.blue to view"),
        AlertCategory::Zap => ("New zap", "Open nostr.blue to view"),
        AlertCategory::DirectMessage => ("New message", "Open nostr.blue to view"),
        AlertCategory::Calendar => ("Calendar update", "Open nostr.blue to view"),
        AlertCategory::Trade => ("P2P trade update", "Open nostr.blue to view"),
        AlertCategory::Reaction => ("New reaction", "Open nostr.blue to view"),
        AlertCategory::Repost => ("New repost", "Open nostr.blue to view"),
    }
}

/// Stateful per-session OS notification suppression evaluator.
#[derive(Clone, Debug)]
pub struct NotificationSuppressionTracker {
    session_start_secs: u64,
    cold_boot_freshness_secs: u64,
    dedupe_window_secs: u64,
    dedupe_memory_secs: u64,
    recent_targets: HashMap<String, u64>,
}

impl NotificationSuppressionTracker {
    pub fn new(session_start_secs: u64) -> Self {
        Self {
            session_start_secs,
            cold_boot_freshness_secs: DEFAULT_COLD_BOOT_FRESHNESS_SECS,
            dedupe_window_secs: DEFAULT_DEDUPE_WINDOW_SECS,
            dedupe_memory_secs: DEFAULT_DEDUPE_MEMORY_SECS,
            recent_targets: HashMap::new(),
        }
    }

    pub fn reset_session(&mut self, session_start_secs: u64) {
        self.session_start_secs = session_start_secs;
        self.recent_targets.clear();
    }

    /// Evaluate whether `candidate` should trigger an OS alert at `now_secs` / `local_hour`.
    pub fn evaluate(
        &mut self,
        config: &NotificationPolicyConfig,
        candidate: &AlertCandidate<'_>,
        now_secs: u64,
        local_hour: u8,
    ) -> AlertDecision {
        // 1. Security & moderation first — never process muted/blocked/self content.
        if candidate.is_self_authored {
            return AlertDecision::Suppress(SuppressReason::SelfAuthored);
        }
        if candidate.is_blocked_or_muted {
            return AlertDecision::Suppress(SuppressReason::BlockedOrMuted);
        }

        // 2. Master & per-category user preferences.
        if !config.os_alerts_enabled {
            return AlertDecision::Suppress(SuppressReason::MasterDisabled);
        }
        if !config.category_enabled(candidate.category) {
            return AlertDecision::Suppress(SuppressReason::CategoryDisabled);
        }

        // 3. Minimum zap threshold.
        if candidate.category == AlertCategory::Zap
            && config.min_zap_sats_alert > 0
            && candidate.zap_sats.unwrap_or(0) < config.min_zap_sats_alert
        {
            return AlertDecision::Suppress(SuppressReason::BelowMinZapSats);
        }

        // 4. Audience scope (Following / WoT / Everyone), honoring zap exemption & TrustVerdict::Inactive.
        let zap_exempt = candidate.category == AlertCategory::Zap && config.alert_zap_exempt;
        let system_category = matches!(
            candidate.category,
            AlertCategory::Trade | AlertCategory::Calendar
        );
        if !zap_exempt && !system_category {
            match config.alert_audience {
                NotificationAudience::Everyone => {}
                NotificationAudience::Following => {
                    if !candidate.is_following_author {
                        return AlertDecision::Suppress(SuppressReason::OutsideAudience);
                    }
                }
                NotificationAudience::Wot => {
                    if candidate.wot_active
                        && !candidate.is_following_author
                        && !candidate.is_wot_trusted_author
                    {
                        return AlertDecision::Suppress(SuppressReason::OutsideAudience);
                    }
                }
            }
        }

        // 5. Quiet hours / Do Not Disturb.
        if config.quiet_hours_enabled
            && is_quiet_hour(local_hour, config.quiet_hours_start, config.quiet_hours_end)
        {
            return AlertDecision::Suppress(SuppressReason::QuietHours);
        }

        // 6. Cold-boot staleness gate (prevents backlog storms on boot/reconnect).
        if !candidate.skip_freshness_gate {
            let pre_session = candidate.created_at_secs < self.session_start_secs;
            let stale = now_secs.saturating_sub(candidate.created_at_secs)
                > self.cold_boot_freshness_secs;
            if pre_session || stale {
                return AlertDecision::Suppress(SuppressReason::StaleColdBoot);
            }
        }

        // 7. Per-(category, target) burst deduplication.
        let target_key = candidate.target_id.unwrap_or(candidate.event_id);
        let dedupe_key = format!("{}|{}", candidate.category.key(), target_key);
        let cutoff = now_secs.saturating_sub(self.dedupe_memory_secs);
        if self.recent_targets.len() >= MAX_DEDUPE_ENTRIES {
            self.recent_targets.retain(|_, ts| *ts >= cutoff);
            if self.recent_targets.len() >= MAX_DEDUPE_ENTRIES {
                self.recent_targets.clear();
            }
        }
        if let Some(&last_ts) = self.recent_targets.get(&dedupe_key)
            && now_secs.saturating_sub(last_ts) < self.dedupe_window_secs
        {
            return AlertDecision::Suppress(SuppressReason::DuplicateWindow);
        }
        self.recent_targets.insert(dedupe_key, now_secs);

        AlertDecision::Allow {
            redacted: config.hide_os_previews,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_candidate(category: AlertCategory, created_at_secs: u64) -> AlertCandidate<'static> {
        AlertCandidate {
            category,
            event_id: "ev1",
            target_id: Some("target1"),
            created_at_secs,
            zap_sats: None,
            is_self_authored: false,
            is_blocked_or_muted: false,
            is_following_author: false,
            is_wot_trusted_author: false,
            wot_active: true,
            skip_freshness_gate: false,
        }
    }

    #[test]
    fn security_filters_run_before_other_checks() {
        let mut tracker = NotificationSuppressionTracker::new(1_000);
        let cfg = NotificationPolicyConfig::default();

        let mut self_c = sample_candidate(AlertCategory::Reply, 1_010);
        self_c.is_self_authored = true;
        assert_eq!(
            tracker.evaluate(&cfg, &self_c, 1_015, 14),
            AlertDecision::Suppress(SuppressReason::SelfAuthored)
        );

        let mut muted_c = sample_candidate(AlertCategory::Reply, 1_010);
        muted_c.is_blocked_or_muted = true;
        assert_eq!(
            tracker.evaluate(&cfg, &muted_c, 1_015, 14),
            AlertDecision::Suppress(SuppressReason::BlockedOrMuted)
        );
    }

    #[test]
    fn quiet_hours_handles_midnight_wrap_and_daytime_ranges() {
        // 22:00 to 07:00
        assert!(is_quiet_hour(22, 22, 7));
        assert!(is_quiet_hour(23, 22, 7));
        assert!(is_quiet_hour(0, 22, 7));
        assert!(is_quiet_hour(6, 22, 7));
        assert!(!is_quiet_hour(7, 22, 7));
        assert!(!is_quiet_hour(14, 22, 7));

        // 09:00 to 17:00
        assert!(is_quiet_hour(9, 9, 17));
        assert!(is_quiet_hour(16, 9, 17));
        assert!(!is_quiet_hour(17, 9, 17));
        assert!(!is_quiet_hour(8, 9, 17));

        // Equal start/end means always quiet
        assert!(is_quiet_hour(12, 5, 5));
    }

    #[test]
    fn wot_and_following_audience_respects_zap_exemption_and_min_sats() {
        let mut tracker = NotificationSuppressionTracker::new(1_000);
        let cfg = NotificationPolicyConfig {
            alert_audience: NotificationAudience::Wot,
            alert_zap_exempt: true,
            min_zap_sats_alert: 100,
            ..Default::default()
        };

        // Untrusted reply suppressed when WoT is active
        let reply = sample_candidate(AlertCategory::Reply, 1_010);
        assert_eq!(
            tracker.evaluate(&cfg, &reply, 1_015, 14),
            AlertDecision::Suppress(SuppressReason::OutsideAudience)
        );

        // Untrusted zap below min sats suppressed
        let mut small_zap = sample_candidate(AlertCategory::Zap, 1_010);
        small_zap.zap_sats = Some(21);
        assert_eq!(
            tracker.evaluate(&cfg, &small_zap, 1_015, 14),
            AlertDecision::Suppress(SuppressReason::BelowMinZapSats)
        );

        // Untrusted zap >= min sats allowed via zap exemption
        let mut big_zap = sample_candidate(AlertCategory::Zap, 1_010);
        big_zap.zap_sats = Some(500);
        assert_eq!(
            tracker.evaluate(&cfg, &big_zap, 1_015, 14),
            AlertDecision::Allow { redacted: false }
        );
    }

    #[test]
    fn cold_boot_and_dedupe_window_suppress_storms() {
        let mut tracker = NotificationSuppressionTracker::new(2_000);
        let cfg = NotificationPolicyConfig {
            hide_os_previews: true,
            ..Default::default()
        };

        // Pre-session historical event suppressed
        let old = sample_candidate(AlertCategory::Mention, 1_990);
        assert_eq!(
            tracker.evaluate(&cfg, &old, 2_005, 12),
            AlertDecision::Suppress(SuppressReason::StaleColdBoot)
        );

        // Fresh event allowed (with redaction flag)
        let fresh1 = sample_candidate(AlertCategory::Mention, 2_004);
        assert_eq!(
            tracker.evaluate(&cfg, &fresh1, 2_005, 12),
            AlertDecision::Allow { redacted: true }
        );

        // Second event on same target within 30s suppressed
        let mut fresh2 = sample_candidate(AlertCategory::Mention, 2_020);
        fresh2.event_id = "ev2";
        assert_eq!(
            tracker.evaluate(&cfg, &fresh2, 2_020, 12),
            AlertDecision::Suppress(SuppressReason::DuplicateWindow)
        );

        // After 30s window elapses, allowed again
        let mut fresh3 = sample_candidate(AlertCategory::Mention, 2_040);
        fresh3.event_id = "ev3";
        assert_eq!(
            tracker.evaluate(&cfg, &fresh3, 2_040, 12),
            AlertDecision::Allow { redacted: true }
        );
    }

    #[test]
    fn local_epoch_day_respects_timezone_offset() {
        // 2025-01-02 02:00:00 UTC
        let utc_ts = 1_735_783_200u64;
        // UTC (0): day N, hour 2
        let utc_day = local_epoch_day(utc_ts, 0);
        assert_eq!(local_hour_from_offset(utc_ts, 0), 2);
        // UTC-5 (-18000s): previous calendar day (21:00 local)
        let est_day = local_epoch_day(utc_ts, -18_000);
        assert_eq!(est_day, utc_day - 1);
        assert_eq!(local_hour_from_offset(utc_ts, -18_000), 21);
    }
}
