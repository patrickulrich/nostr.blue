//! Pure-Rust Personal Fitness Insights Engine (NIP-101e + Health Connect).
//!
//! Computes weekly goal progress (with completed-days pace fairness), rest-day-safe
//! weekly goal streaks, 12-week stacked categorical trends, 18-week calendar
//! heatmaps, weekday/daypart profiles, 4-week activity mix deltas, and personal
//! records — with zero external dependencies and zero `std::time` calls.

use crate::sort::CompactSortExt;
use crate::nips::nip101e::{ExerciseType, WorkoutRecord};
use crate::workout_merger::DetectedWorkout;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Optional per-activity weekly distance target (in meters).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistanceGoal {
    pub exercise: ExerciseType,
    pub weekly_meters: u32,
}

/// Encrypted personal weekly fitness goals (synced via NIP-78 `UserPrefsBlob`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FitnessGoals {
    /// Weekly active movement minutes target (WHO default: 150 min/week).
    #[serde(default = "default_weekly_active_minutes")]
    pub weekly_active_minutes: u32,
    /// Target number of movement workouts per week (default: 4).
    #[serde(default = "default_weekly_workouts")]
    pub weekly_workouts: u32,
    /// Target distinct active days per week (default: 4).
    #[serde(default = "default_weekly_active_days")]
    pub weekly_active_days: u32,
    /// Optional per-sport weekly distance goal (e.g. 20 km running).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_goal: Option<DistanceGoal>,
    /// Calendar week start (`true` = Monday ISO-8601, `false` = Sunday).
    #[serde(default = "default_week_starts_monday")]
    pub week_starts_monday: bool,
}

fn default_weekly_active_minutes() -> u32 {
    150
}
fn default_weekly_workouts() -> u32 {
    4
}
fn default_weekly_active_days() -> u32 {
    4
}
fn default_week_starts_monday() -> bool {
    true
}

impl Default for FitnessGoals {
    fn default() -> Self {
        Self {
            weekly_active_minutes: default_weekly_active_minutes(),
            weekly_workouts: default_weekly_workouts(),
            weekly_active_days: default_weekly_active_days(),
            distance_goal: None,
            week_starts_monday: default_week_starts_monday(),
        }
    }
}

/// Origin of a personal training entry (Nostr `kind:1301` or Android Health Connect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrainingSource {
    Nostr { event_id: String },
    HealthConnect { id: String, app: String },
}

/// Unified personal training entry normalized from NIP-101e `WorkoutRecord`
/// or Health Connect `DetectedWorkout`.
#[derive(Clone, Debug, PartialEq)]
pub struct TrainingEntry {
    pub id: String,
    pub timestamp_secs: u64,
    pub exercise: Option<ExerciseType>,
    pub title: Option<String>,
    pub duration_seconds: u64,
    pub distance_meters: Option<f64>,
    pub elevation_gain_meters: Option<f64>,
    pub calories: Option<u32>,
    pub avg_heart_rate: Option<u32>,
    pub steps: Option<u32>,
    pub total_volume_kg: Option<f64>,
    pub source: TrainingSource,
}

impl TrainingEntry {
    pub fn from_workout_record(rec: &WorkoutRecord) -> Self {
        let timestamp_secs = rec
            .workout_start_time
            .or(rec.start)
            .unwrap_or(rec.created_at);
        let groups = rec.exercise_groups();
        let total_volume_kg: Option<f64> = if groups.iter().any(|g| g.total_volume_kg().is_some()) {
            Some(groups.iter().filter_map(|g| g.total_volume_kg()).sum())
        } else {
            None
        };
        Self {
            id: rec.event_id.clone(),
            timestamp_secs,
            exercise: rec.activity_type(),
            title: rec.title.clone(),
            duration_seconds: rec.effective_duration_seconds().unwrap_or(0),
            distance_meters: rec
                .distance
                .as_ref()
                .map(|d| d.to_meters())
                .filter(|m| m.is_finite() && *m > 0.0),
            elevation_gain_meters: rec
                .elevation_gain
                .as_ref()
                .map(|e| e.to_meters())
                .filter(|m| m.is_finite() && *m > 0.0),
            calories: rec.calories,
            avg_heart_rate: rec.avg_heart_rate,
            steps: rec.steps,
            total_volume_kg: total_volume_kg.filter(|v| v.is_finite() && *v > 0.0),
            source: TrainingSource::Nostr {
                event_id: rec.event_id.clone(),
            },
        }
    }

    pub fn from_detected_workout(w: &DetectedWorkout) -> Self {
        Self {
            id: format!("hc:{}", w.id),
            timestamp_secs: w.start_time_epoch_seconds,
            exercise: Some(w.exercise),
            title: w.title.clone(),
            duration_seconds: w.duration_seconds,
            distance_meters: w.distance_meters.filter(|m| m.is_finite() && *m > 0.0),
            elevation_gain_meters: w.elevation_gain_meters.filter(|m| m.is_finite() && *m > 0.0),
            calories: w.calories,
            avg_heart_rate: w.avg_heart_rate,
            steps: w.steps,
            total_volume_kg: None,
            source: TrainingSource::HealthConnect {
                id: w.id.clone(),
                app: w.source.clone(),
            },
        }
    }

    pub fn is_movement(&self) -> bool {
        is_movement_activity(self.exercise)
    }

    pub fn nostr_event_id(&self) -> Option<&str> {
        match &self.source {
            TrainingSource::Nostr { event_id } => Some(event_id.as_str()),
            TrainingSource::HealthConnect { .. } => None,
        }
    }
}

/// Non-movement wellness logs (`Diet`, `Fasting`, `Meditation`) stay visible in
/// the training log but are excluded from active-movement goals, streaks, and
/// exercise heatmaps.
pub fn is_movement_activity(ex: Option<ExerciseType>) -> bool {
    !matches!(
        ex,
        Some(ExerciseType::Diet | ExerciseType::Fasting | ExerciseType::Meditation)
    )
}

/// Merge Nostr `kind:1301` workouts with Android Health Connect sessions,
/// dropping Health Connect entries that match an already-published Nostr
/// workout (same exercise type within ±180 seconds).
pub fn dedup_training_entries(
    nostr_entries: Vec<TrainingEntry>,
    hc_entries: Vec<TrainingEntry>,
) -> Vec<TrainingEntry> {
    let mut merged = nostr_entries;
    for hc in hc_entries {
        let already_published = merged.iter().any(|n| {
            let same_type = n.exercise == hc.exercise || n.exercise.is_none();
            let dt = n.timestamp_secs.abs_diff(hc.timestamp_secs);
            same_type && dt <= 180
        });
        if !already_published {
            merged.push(hc);
        }
    }
    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.timestamp_secs));
    merged
}

// ─── Pure Calendar & Pace Math ──────────────────────────────────────────────

fn duration_to_minutes_u64(duration_seconds: u64) -> u64 {
    duration_seconds.saturating_add(30) / 60
}

fn duration_to_minutes_u32(duration_seconds: u64) -> u32 {
    u32::try_from(duration_to_minutes_u64(duration_seconds)).unwrap_or(u32::MAX)
}

fn add_finite_non_neg(acc: f64, delta: f64) -> f64 {
    if !delta.is_finite() || delta <= 0.0 {
        return acc;
    }
    let next = acc + delta;
    if next.is_finite() { next } else { acc }
}

/// Signed day index since Unix epoch (1970-01-01 = 0), adjusted by timezone offset.
pub fn day_index(ts_secs: u64, tz_offset_secs: i64) -> i64 {
    let ts_i64 = i64::try_from(ts_secs).unwrap_or(i64::MAX);
    let local = ts_i64.saturating_add(tz_offset_secs);
    local.div_euclid(86_400)
}

/// Weekday index (`0 = Mon .. 6 = Sun`). Unix epoch 1970-01-01 was Thursday (`3`).
pub fn weekday_mon0(day: i64) -> usize {
    day.saturating_add(3).rem_euclid(7) as usize
}

/// First day index of the calendar week containing `day`.
pub fn week_start_day(day: i64, week_starts_monday: bool) -> i64 {
    let offset = if week_starts_monday {
        weekday_mon0(day) as i64
    } else {
        // Sunday = 0 .. Saturday = 6
        ((weekday_mon0(day) + 1) % 7) as i64
    };
    day.saturating_sub(offset)
}

/// Local hour of day (`0..=23`).
pub fn hour_of_day(ts_secs: u64, tz_offset_secs: i64) -> u8 {
    let ts_i64 = i64::try_from(ts_secs).unwrap_or(i64::MAX);
    let local = ts_i64.saturating_add(tz_offset_secs);
    (local.rem_euclid(86_400) / 3600) as u8
}

/// Format day index into compact `"Mon D"` label using Howard Hinnant's civil algorithm.
pub fn format_short_day(day: i64) -> String {
    let z = day + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS.get((m as usize).saturating_sub(1)).copied().unwrap_or("");
    format!("{mon} {d}")
}

/// Goal pacing status evaluated fairly against *completed* days of the week.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalPaceStatus {
    Met,
    OnTrack,
    Behind,
}

impl GoalPaceStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Met => "Goal Met",
            Self::OnTrack => "On Track",
            Self::Behind => "Behind Pace",
        }
    }
}

/// Evaluate progress fairly against *completed* days (`completed_days = 0..=6`)
/// so the morning of Day 1 never reports "Behind Pace".
pub fn evaluate_pace(current: f64, target: f64, completed_days: u32) -> GoalPaceStatus {
    if target <= 0.0 || current >= target {
        return GoalPaceStatus::Met;
    }
    if completed_days == 0 {
        return GoalPaceStatus::OnTrack;
    }
    let expected = target * (f64::from(completed_days) / 7.0);
    if current + 1e-6 >= expected * 0.85 {
        GoalPaceStatus::OnTrack
    } else {
        GoalPaceStatus::Behind
    }
}

// ─── Computed Dashboard Snapshots ───────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct GoalProgressSummary {
    pub active_minutes: u32,
    pub active_minutes_goal: u32,
    pub minutes_pace: GoalPaceStatus,
    pub workouts: u32,
    pub workouts_goal: u32,
    pub workouts_pace: GoalPaceStatus,
    pub active_days: u32,
    pub active_days_goal: u32,
    pub active_days_pace: GoalPaceStatus,
    pub distance_goal: Option<DistanceGoal>,
    pub distance_meters: f64,
    pub distance_pace: Option<GoalPaceStatus>,
    pub total_calories: u32,
    pub total_elevation_meters: f64,
    pub completed_days_in_week: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreakSummary {
    pub current_weeks: u32,
    pub best_weeks: u32,
    pub this_week_met: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WeeklyTrendBucket {
    pub week_start_day: i64,
    pub label: String,
    pub total_minutes: u32,
    pub workouts: u32,
    /// Stacked minutes aligned with `FitnessInsights::top_activities` (0..3) + `other_minutes`.
    pub top_minutes: Vec<u32>,
    pub other_minutes: u32,
    pub met_goal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeatmapDay {
    pub day: i64,
    pub label: String,
    pub minutes: u32,
    pub workouts: u32,
    /// Intensity level `0..=4` (0 = rest day, 1 = <20m, 2 = <45m, 3 = <75m, 4 = 75m+).
    pub level: u8,
    pub is_today: bool,
    pub is_future: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeekdayBucket {
    pub short_label: &'static str,
    pub workouts: u32,
    pub minutes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaypartBucket {
    pub label: &'static str,
    pub range_label: &'static str,
    pub workouts: u32,
    pub minutes: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivityMixRow {
    pub exercise: ExerciseType,
    pub recent_4w_minutes: u32,
    pub recent_4w_workouts: u32,
    pub prior_4w_minutes: u32,
    /// Percentage delta vs prior 4 weeks (`None` when prior was 0).
    pub delta_pct: Option<i32>,
    /// Share of recent 4-week movement time (`0.0..=1.0`).
    pub share: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonalRecordKind {
    LongestDistance,
    LongestDuration,
    FastestRunPace,
    FastestRideSpeed,
    HighestElevation,
    HighestVolume,
}

impl PersonalRecordKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::LongestDistance => "Longest Distance",
            Self::LongestDuration => "Longest Session",
            Self::FastestRunPace => "Fastest Run Pace",
            Self::FastestRideSpeed => "Fastest Ride Speed",
            Self::HighestElevation => "Biggest Climb",
            Self::HighestVolume => "Heaviest Session Volume",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersonalRecord {
    pub kind: PersonalRecordKind,
    pub exercise: Option<ExerciseType>,
    pub raw_value: f64,
    pub duration_seconds: u64,
    pub distance_meters: Option<f64>,
    pub timestamp_secs: u64,
    pub is_new_this_week: bool,
    pub nostr_event_id: Option<String>,
}

/// Complete computed My Fitness dashboard model.
#[derive(Clone, Debug, PartialEq)]
pub struct FitnessInsights {
    pub total_movement_workouts_26w: usize,
    pub total_movement_minutes_26w: u32,
    pub this_week: GoalProgressSummary,
    pub streak: StreakSummary,
    /// Fixed top-3 categorical activities for consistent palette across charts.
    pub top_activities: Vec<ExerciseType>,
    pub weekly_trend_12w: Vec<WeeklyTrendBucket>,
    pub heatmap_18w: Vec<HeatmapDay>,
    pub weekday_profile: [WeekdayBucket; 7],
    pub daypart_profile: [DaypartBucket; 4],
    pub activity_mix_4w: Vec<ActivityMixRow>,
    pub personal_records: Vec<PersonalRecord>,
    pub recent_entries: Vec<TrainingEntry>,
}

impl FitnessInsights {
    pub fn build(
        entries: &[TrainingEntry],
        goals: &FitnessGoals,
        now_secs: u64,
        tz_offset_secs: i64,
    ) -> Self {
        let today = day_index(now_secs, tz_offset_secs);
        let this_week_start = week_start_day(today, goals.week_starts_monday);
        let completed_days_in_week = (today - this_week_start).clamp(0, 6) as u32;
        let window_26w_start = this_week_start - 25 * 7;

        let mut sorted_all: Vec<TrainingEntry> = entries.to_vec();
        sorted_all.sort_compact_by_key(|e| std::cmp::Reverse(e.timestamp_secs));

        // Filter to movement entries within the 26-week horizon
        let movement_26w: Vec<&TrainingEntry> = sorted_all
            .iter()
            .filter(|e| e.is_movement())
            .filter(|e| {
                let d = day_index(e.timestamp_secs, tz_offset_secs);
                d >= window_26w_start && d <= today
            })
            .collect();

        // Top 3 categorical activities across 26w (by total minutes, deterministic tiebreak)
        let mut mins_by_type: HashMap<ExerciseType, u64> = HashMap::new();
        for e in &movement_26w {
            if let Some(ex) = e.exercise {
                let entry = mins_by_type.entry(ex).or_insert(0);
                *entry = entry.saturating_add(duration_to_minutes_u64(e.duration_seconds));
            }
        }
        let mut ranked_types: Vec<(ExerciseType, u64)> = mins_by_type.into_iter().collect();
        ranked_types.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.code().cmp(b.0.code())));
        let top_activities: Vec<ExerciseType> = ranked_types
            .into_iter()
            .take(3)
            .map(|(ex, _)| ex)
            .collect();

        // Aggregate per-week metrics across 26 weeks
        struct WeekAgg {
            minutes: u32,
            workouts: u32,
            days: HashSet<i64>,
            by_type: HashMap<ExerciseType, u32>,
            calories: u32,
            elevation: f64,
            goal_distance_meters: f64,
        }
        let mut weeks: HashMap<i64, WeekAgg> = HashMap::new();
        let mut days_agg: HashMap<i64, (u32, u32)> = HashMap::new();
        let mut weekday_counts = [(0u32, 0u32); 7];
        let mut daypart_counts = [(0u32, 0u32); 4];

        let mut total_movement_minutes_26w = 0u32;

        for e in &movement_26w {
            let d = day_index(e.timestamp_secs, tz_offset_secs);
            let wk = week_start_day(d, goals.week_starts_monday);
            let mins = duration_to_minutes_u32(e.duration_seconds);
            total_movement_minutes_26w = total_movement_minutes_26w.saturating_add(mins);

            let agg = weeks.entry(wk).or_insert_with(|| WeekAgg {
                minutes: 0,
                workouts: 0,
                days: HashSet::new(),
                by_type: HashMap::new(),
                calories: 0,
                elevation: 0.0,
                goal_distance_meters: 0.0,
            });
            agg.minutes = agg.minutes.saturating_add(mins);
            agg.workouts = agg.workouts.saturating_add(1);
            agg.days.insert(d);
            if let Some(ex) = e.exercise {
                let entry = agg.by_type.entry(ex).or_insert(0);
                *entry = entry.saturating_add(mins);
            }
            if let Some(kcal) = e.calories {
                agg.calories = agg.calories.saturating_add(kcal);
            }
            if let Some(elev) = e.elevation_gain_meters {
                agg.elevation = add_finite_non_neg(agg.elevation, elev);
            }
            if let Some(ref dg) = goals.distance_goal
                && e.exercise == Some(dg.exercise)
                && let Some(dist) = e.distance_meters
            {
                agg.goal_distance_meters = add_finite_non_neg(agg.goal_distance_meters, dist);
            }

            let day_entry = days_agg.entry(d).or_insert((0, 0));
            day_entry.0 = day_entry.0.saturating_add(mins);
            day_entry.1 = day_entry.1.saturating_add(1);

            let wd = weekday_mon0(d);
            weekday_counts[wd].0 = weekday_counts[wd].0.saturating_add(1);
            weekday_counts[wd].1 = weekday_counts[wd].1.saturating_add(mins);

            let hr = hour_of_day(e.timestamp_secs, tz_offset_secs);
            let dp = match hr {
                4..=8 => 0,
                9..=13 => 1,
                14..=17 => 2,
                _ => 3,
            };
            daypart_counts[dp].0 = daypart_counts[dp].0.saturating_add(1);
            daypart_counts[dp].1 = daypart_counts[dp].1.saturating_add(mins);
        }

        let week_met_goal = |agg: &WeekAgg| -> bool {
            let mins_ok = goals.weekly_active_minutes > 0
                && agg.minutes >= goals.weekly_active_minutes;
            let wk_ok = goals.weekly_workouts > 0 && agg.workouts >= goals.weekly_workouts;
            let days_ok =
                goals.weekly_active_days > 0 && (agg.days.len() as u32) >= goals.weekly_active_days;
            mins_ok || wk_ok || days_ok
        };

        // This week summary
        let cur = weeks.get(&this_week_start);
        let cur_minutes = cur.map(|w| w.minutes).unwrap_or(0);
        let cur_workouts = cur.map(|w| w.workouts).unwrap_or(0);
        let cur_active_days = cur.map(|w| w.days.len() as u32).unwrap_or(0);
        let cur_calories = cur.map(|w| w.calories).unwrap_or(0);
        let cur_elevation = cur.map(|w| w.elevation).unwrap_or(0.0);
        let cur_dist = cur.map(|w| w.goal_distance_meters).unwrap_or(0.0);

        let distance_pace = goals.distance_goal.as_ref().map(|dg| {
            evaluate_pace(cur_dist, f64::from(dg.weekly_meters), completed_days_in_week)
        });

        let this_week = GoalProgressSummary {
            active_minutes: cur_minutes,
            active_minutes_goal: goals.weekly_active_minutes,
            minutes_pace: evaluate_pace(
                f64::from(cur_minutes),
                f64::from(goals.weekly_active_minutes),
                completed_days_in_week,
            ),
            workouts: cur_workouts,
            workouts_goal: goals.weekly_workouts,
            workouts_pace: evaluate_pace(
                f64::from(cur_workouts),
                f64::from(goals.weekly_workouts),
                completed_days_in_week,
            ),
            active_days: cur_active_days,
            active_days_goal: goals.weekly_active_days,
            active_days_pace: evaluate_pace(
                f64::from(cur_active_days),
                f64::from(goals.weekly_active_days),
                completed_days_in_week,
            ),
            distance_goal: goals.distance_goal.clone(),
            distance_meters: cur_dist,
            distance_pace,
            total_calories: cur_calories,
            total_elevation_meters: cur_elevation,
            completed_days_in_week,
        };

        // Weekly-goal streak across the 26-week window (rest-day safe!)
        let this_week_met = cur.is_some_and(week_met_goal);
        let mut completed_run = 0u32;
        for w_back in 1..26i64 {
            let wk = this_week_start - w_back * 7;
            if weeks.get(&wk).is_some_and(week_met_goal) {
                completed_run += 1;
            } else {
                break;
            }
        }
        let current_weeks = completed_run + u32::from(this_week_met);

        let mut best_weeks = 0u32;
        let mut scan_run = 0u32;
        for w_idx in (0..26i64).rev() {
            let wk = this_week_start - w_idx * 7;
            if weeks.get(&wk).is_some_and(week_met_goal) {
                scan_run += 1;
                best_weeks = best_weeks.max(scan_run);
            } else {
                scan_run = 0;
            }
        }

        let streak = StreakSummary {
            current_weeks,
            best_weeks: best_weeks.max(current_weeks),
            this_week_met,
        };

        // 12-week stacked trend
        let mut weekly_trend_12w = Vec::with_capacity(12);
        for w_back in (0..12i64).rev() {
            let wk = this_week_start - w_back * 7;
            let agg = weeks.get(&wk);
            let total_minutes = agg.map(|w| w.minutes).unwrap_or(0);
            let workouts = agg.map(|w| w.workouts).unwrap_or(0);
            let met_goal = agg.is_some_and(week_met_goal);
            let mut top_minutes = Vec::with_capacity(top_activities.len());
            let mut top_sum = 0u32;
            for ex in &top_activities {
                let m = agg.and_then(|w| w.by_type.get(ex).copied()).unwrap_or(0);
                top_minutes.push(m);
                top_sum = top_sum.saturating_add(m);
            }
            let other_minutes = total_minutes.saturating_sub(top_sum);
            weekly_trend_12w.push(WeeklyTrendBucket {
                week_start_day: wk,
                label: format_short_day(wk),
                total_minutes,
                workouts,
                top_minutes,
                other_minutes,
                met_goal,
            });
        }

        // 18-week calendar heatmap (18 × 7 = 126 cells, starting at week_start of 17 weeks ago)
        let heatmap_start = this_week_start - 17 * 7;
        let mut heatmap_18w = Vec::with_capacity(18 * 7);
        for offset in 0..(18 * 7i64) {
            let d = heatmap_start + offset;
            let (mins, count) = days_agg.get(&d).copied().unwrap_or((0, 0));
            let level = if mins == 0 && count == 0 {
                0
            } else if mins < 20 {
                1
            } else if mins < 45 {
                2
            } else if mins < 75 {
                3
            } else {
                4
            };
            heatmap_18w.push(HeatmapDay {
                day: d,
                label: format_short_day(d),
                minutes: mins,
                workouts: count,
                level,
                is_today: d == today,
                is_future: d > today,
            });
        }

        const WD_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let weekday_profile: [WeekdayBucket; 7] = std::array::from_fn(|i| WeekdayBucket {
            short_label: WD_LABELS[i],
            workouts: weekday_counts[i].0,
            minutes: weekday_counts[i].1,
        });

        let daypart_profile = [
            DaypartBucket {
                label: "Morning",
                range_label: "4–9 AM",
                workouts: daypart_counts[0].0,
                minutes: daypart_counts[0].1,
            },
            DaypartBucket {
                label: "Midday",
                range_label: "9 AM–2 PM",
                workouts: daypart_counts[1].0,
                minutes: daypart_counts[1].1,
            },
            DaypartBucket {
                label: "Afternoon",
                range_label: "2–6 PM",
                workouts: daypart_counts[2].0,
                minutes: daypart_counts[2].1,
            },
            DaypartBucket {
                label: "Evening",
                range_label: "6 PM–4 AM",
                workouts: daypart_counts[3].0,
                minutes: daypart_counts[3].1,
            },
        ];

        // 4-week activity mix vs prior 4 weeks
        let recent_4w_start = today - 27;
        let prior_4w_start = today - 55;
        let mut recent_map: HashMap<ExerciseType, (u32, u32)> = HashMap::new();
        let mut prior_map: HashMap<ExerciseType, u32> = HashMap::new();
        let mut total_recent_mins = 0u32;

        for e in &movement_26w {
            let Some(ex) = e.exercise else { continue };
            let d = day_index(e.timestamp_secs, tz_offset_secs);
            let mins = duration_to_minutes_u32(e.duration_seconds);
            if d >= recent_4w_start {
                let entry = recent_map.entry(ex).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(mins);
                entry.1 = entry.1.saturating_add(1);
                total_recent_mins = total_recent_mins.saturating_add(mins);
            } else if d >= prior_4w_start {
                let entry = prior_map.entry(ex).or_insert(0);
                *entry = entry.saturating_add(mins);
            }
        }
        let mut activity_mix_4w: Vec<ActivityMixRow> = recent_map
            .into_iter()
            .map(|(exercise, (r_mins, r_count))| {
                let p_mins = prior_map.get(&exercise).copied().unwrap_or(0);
                let delta_pct = if p_mins > 0 {
                    let raw = ((r_mins as f64 - p_mins as f64) / p_mins as f64) * 100.0;
                    if raw.is_finite() {
                        Some(raw.clamp(f64::from(i32::MIN), f64::from(i32::MAX)).round() as i32)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let share = if total_recent_mins > 0 {
                    f64::from(r_mins) / f64::from(total_recent_mins)
                } else {
                    0.0
                };
                ActivityMixRow {
                    exercise,
                    recent_4w_minutes: r_mins,
                    recent_4w_workouts: r_count,
                    prior_4w_minutes: p_mins,
                    delta_pct,
                    share,
                }
            })
            .collect();
        activity_mix_4w.sort_compact_by(|a, b| {
            b.recent_4w_minutes
                .cmp(&a.recent_4w_minutes)
                .then_with(|| b.recent_4w_workouts.cmp(&a.recent_4w_workouts))
        });

        // Personal Records across the 26-week history, with `is_new_this_week` flag
        let personal_records = compute_personal_records(
            &movement_26w,
            this_week_start,
            tz_offset_secs,
        );

        let total_movement_workouts_26w = movement_26w.len();
        let recent_entries = sorted_all.into_iter().take(40).collect();

        Self {
            total_movement_workouts_26w,
            total_movement_minutes_26w,
            this_week,
            streak,
            top_activities,
            weekly_trend_12w,
            heatmap_18w,
            weekday_profile,
            daypart_profile,
            activity_mix_4w,
            personal_records,
            recent_entries,
        }
    }
}

fn compute_personal_records(
    entries: &[&TrainingEntry],
    this_week_start: i64,
    tz_offset_secs: i64,
) -> Vec<PersonalRecord> {
    let mut records = Vec::new();
    let is_this_week = |ts: u64| day_index(ts, tz_offset_secs) >= this_week_start;

    // 1. Longest Distance
    if let Some(best) = entries
        .iter()
        .filter_map(|e| {
            e.distance_meters
                .filter(|d| d.is_finite() && *d > 0.0)
                .map(|d| (*e, d))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        records.push(PersonalRecord {
            kind: PersonalRecordKind::LongestDistance,
            exercise: best.0.exercise,
            raw_value: best.1,
            duration_seconds: best.0.duration_seconds,
            distance_meters: Some(best.1),
            timestamp_secs: best.0.timestamp_secs,
            is_new_this_week: is_this_week(best.0.timestamp_secs),
            nostr_event_id: best.0.nostr_event_id().map(str::to_string),
        });
    }

    // 2. Longest Session
    if let Some(best) = entries
        .iter()
        .filter(|e| e.duration_seconds > 0)
        .max_by_key(|e| e.duration_seconds)
    {
        records.push(PersonalRecord {
            kind: PersonalRecordKind::LongestDuration,
            exercise: best.exercise,
            raw_value: best.duration_seconds as f64,
            duration_seconds: best.duration_seconds,
            distance_meters: best.distance_meters,
            timestamp_secs: best.timestamp_secs,
            is_new_this_week: is_this_week(best.timestamp_secs),
            nostr_event_id: best.nostr_event_id().map(str::to_string),
        });
    }

    // 3. Fastest Run Pace (runs >= 1 km to avoid GPS noise)
    if let Some(best) = entries
        .iter()
        .filter(|e| e.exercise == Some(ExerciseType::Running))
        .filter_map(|e| {
            let d = e.distance_meters.filter(|d| d.is_finite())?;
            if d >= 1000.0 && e.duration_seconds > 60 {
                let sec_per_km = (e.duration_seconds as f64) / (d / 1000.0);
                sec_per_km.is_finite().then_some((*e, sec_per_km))
            } else {
                None
            }
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
    {
        records.push(PersonalRecord {
            kind: PersonalRecordKind::FastestRunPace,
            exercise: Some(ExerciseType::Running),
            raw_value: best.1,
            duration_seconds: best.0.duration_seconds,
            distance_meters: best.0.distance_meters,
            timestamp_secs: best.0.timestamp_secs,
            is_new_this_week: is_this_week(best.0.timestamp_secs),
            nostr_event_id: best.0.nostr_event_id().map(str::to_string),
        });
    }

    // 4. Fastest Ride Speed (rides >= 5 km)
    if let Some(best) = entries
        .iter()
        .filter(|e| e.exercise == Some(ExerciseType::Cycling))
        .filter_map(|e| {
            let d = e.distance_meters.filter(|d| d.is_finite())?;
            if d >= 5000.0 && e.duration_seconds > 300 {
                let kmh = (d / 1000.0) / (e.duration_seconds as f64 / 3600.0);
                kmh.is_finite().then_some((*e, kmh))
            } else {
                None
            }
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        records.push(PersonalRecord {
            kind: PersonalRecordKind::FastestRideSpeed,
            exercise: Some(ExerciseType::Cycling),
            raw_value: best.1,
            duration_seconds: best.0.duration_seconds,
            distance_meters: best.0.distance_meters,
            timestamp_secs: best.0.timestamp_secs,
            is_new_this_week: is_this_week(best.0.timestamp_secs),
            nostr_event_id: best.0.nostr_event_id().map(str::to_string),
        });
    }

    // 5. Highest Elevation Gain
    if let Some(best) = entries
        .iter()
        .filter_map(|e| {
            e.elevation_gain_meters
                .filter(|m| m.is_finite() && *m > 0.0)
                .map(|m| (*e, m))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        records.push(PersonalRecord {
            kind: PersonalRecordKind::HighestElevation,
            exercise: best.0.exercise,
            raw_value: best.1,
            duration_seconds: best.0.duration_seconds,
            distance_meters: best.0.distance_meters,
            timestamp_secs: best.0.timestamp_secs,
            is_new_this_week: is_this_week(best.0.timestamp_secs),
            nostr_event_id: best.0.nostr_event_id().map(str::to_string),
        });
    }

    // 6. Highest Strength Volume
    if let Some(best) = entries
        .iter()
        .filter_map(|e| {
            e.total_volume_kg
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| (*e, v))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        records.push(PersonalRecord {
            kind: PersonalRecordKind::HighestVolume,
            exercise: best.0.exercise,
            raw_value: best.1,
            duration_seconds: best.0.duration_seconds,
            distance_meters: best.0.distance_meters,
            timestamp_secs: best.0.timestamp_secs,
            is_new_this_week: is_this_week(best.0.timestamp_secs),
            nostr_event_id: best.0.nostr_event_id().map(str::to_string),
        });
    }

    records
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(
        id: &str,
        ts: u64,
        ex: ExerciseType,
        mins: u64,
        dist_m: Option<f64>,
    ) -> TrainingEntry {
        TrainingEntry {
            id: id.to_string(),
            timestamp_secs: ts,
            exercise: Some(ex),
            title: None,
            duration_seconds: mins * 60,
            distance_meters: dist_m,
            elevation_gain_meters: None,
            calories: Some(300),
            avg_heart_rate: None,
            steps: None,
            total_volume_kg: None,
            source: TrainingSource::Nostr {
                event_id: id.to_string(),
            },
        }
    }

    #[test]
    fn who_defaults_and_pace_fairness_on_day_one() {
        let goals = FitnessGoals::default();
        assert_eq!(goals.weekly_active_minutes, 150);
        // Monday morning (0 completed days): 0 minutes is OnTrack, never Behind!
        assert_eq!(evaluate_pace(0.0, 150.0, 0), GoalPaceStatus::OnTrack);
        // After 5 completed days (Saturday), 10 minutes is Behind
        assert_eq!(evaluate_pace(10.0, 150.0, 5), GoalPaceStatus::Behind);
        // Hitting goal is Met regardless of day
        assert_eq!(evaluate_pace(150.0, 150.0, 2), GoalPaceStatus::Met);
    }

    #[test]
    fn excludes_non_movement_activities_from_goals_and_streaks() {
        // 2026-06-17 Wednesday 12:00 UTC -> Monday was 2026-06-15
        let wed_noon = 1_781_697_600u64;
        let entries = vec![
            mk_entry("m1", wed_noon - 3600, ExerciseType::Meditation, 60, None),
            mk_entry("d1", wed_noon - 7200, ExerciseType::Diet, 30, None),
            mk_entry("f1", wed_noon - 10800, ExerciseType::Fasting, 720, None),
            mk_entry("r1", wed_noon - 1800, ExerciseType::Running, 40, Some(7500.0)),
        ];
        let insights = FitnessInsights::build(&entries, &FitnessGoals::default(), wed_noon, 0);
        assert_eq!(insights.this_week.active_minutes, 40);
        assert_eq!(insights.this_week.workouts, 1);
        assert_eq!(insights.this_week.active_days, 1);
        // All 4 still appear in recent log
        assert_eq!(insights.recent_entries.len(), 4);
    }

    #[test]
    fn weekly_goal_streak_is_rest_day_safe_and_flags_new_prs() {
        // Choose a Wednesday noon UTC
        let now = 1_781_697_600u64;
        let one_day = 86_400u64;
        let one_week = 7 * one_day;
        let entries = vec![
            // This week: 10km run (60 min) -> new PR, not yet 150m goal
            mk_entry("w0", now - 3600, ExerciseType::Running, 60, Some(10_000.0)),
            // Last week: 2 long sessions = 160 min (rest days in between -> still meets weekly goal!)
            mk_entry("w1a", now - one_week, ExerciseType::Cycling, 90, Some(30_000.0)),
            mk_entry("w1b", now - one_week + 2 * one_day, ExerciseType::Running, 70, Some(8_000.0)),
            // 2 weeks ago: 155 min -> meets weekly goal
            mk_entry("w2a", now - 2 * one_week, ExerciseType::Hiking, 155, Some(12_000.0)),
        ];
        let insights = FitnessInsights::build(&entries, &FitnessGoals::default(), now, 0);
        assert_eq!(insights.streak.current_weeks, 2);
        assert_eq!(insights.streak.best_weeks, 2);
        assert!(!insights.streak.this_week_met);
        assert_eq!(insights.weekly_trend_12w.len(), 12);
        assert_eq!(insights.heatmap_18w.len(), 126);

        // Fastest run pace should be marked new this week (10km in 60m = 6:00/km vs 8km in 70m = 8:45/km)
        let run_pr = insights
            .personal_records
            .iter()
            .find(|p| p.kind == PersonalRecordKind::FastestRunPace)
            .expect("run PR present");
        assert!(run_pr.is_new_this_week);
    }

    #[test]
    fn health_connect_dedup_prefers_nostr_event_within_180s() {
        let ts = 1_780_000_000u64;
        let nostr = vec![mk_entry("ev1", ts, ExerciseType::Running, 30, Some(5000.0))];
        let mut hc_dup = mk_entry("hc1", ts + 90, ExerciseType::Running, 30, Some(5000.0));
        hc_dup.source = TrainingSource::HealthConnect {
            id: "1".to_string(),
            app: "Garmin".to_string(),
        };
        let mut hc_new = mk_entry("hc2", ts - 10_000, ExerciseType::Cycling, 45, Some(18_000.0));
        hc_new.source = TrainingSource::HealthConnect {
            id: "2".to_string(),
            app: "Garmin".to_string(),
        };
        let merged = dedup_training_entries(nostr, vec![hc_dup, hc_new]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|e| e.id == "ev1"));
        assert!(merged.iter().any(|e| e.id == "hc2"));
    }

    #[test]
    fn handles_extreme_durations_and_non_finite_floats_without_overflow() {
        let now = 1_781_697_600u64;
        let hostile = TrainingEntry {
            id: "hostile".to_string(),
            timestamp_secs: now - 100,
            exercise: Some(ExerciseType::Running),
            title: None,
            duration_seconds: u64::MAX,
            distance_meters: Some(f64::NAN),
            elevation_gain_meters: Some(f64::INFINITY),
            calories: Some(u32::MAX),
            avg_heart_rate: None,
            steps: None,
            total_volume_kg: Some(f64::NEG_INFINITY),
            source: TrainingSource::Nostr {
                event_id: "hostile".to_string(),
            },
        };
        let second = TrainingEntry {
            id: "hostile2".to_string(),
            timestamp_secs: now - 200,
            exercise: Some(ExerciseType::Running),
            title: None,
            duration_seconds: u64::MAX - 10,
            distance_meters: Some(-500.0),
            elevation_gain_meters: Some(120.0),
            calories: Some(500),
            avg_heart_rate: None,
            steps: None,
            total_volume_kg: Some(250.0),
            source: TrainingSource::Nostr {
                event_id: "hostile2".to_string(),
            },
        };
        let insights = FitnessInsights::build(&[hostile, second], &FitnessGoals::default(), now, 0);
        assert_eq!(insights.this_week.active_minutes, u32::MAX);
        assert_eq!(insights.this_week.total_calories, u32::MAX);
        assert!(insights.this_week.total_elevation_meters.is_finite());
        assert_eq!(insights.this_week.total_elevation_meters, 120.0);
        assert!(
            insights
                .personal_records
                .iter()
                .all(|pr| pr.raw_value.is_finite())
        );
    }
}
