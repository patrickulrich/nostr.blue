//! Direction phase classification & inline countdown timer extraction.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookingPhase {
    Prep,
    ActiveCook,
    SimmerOrBake,
    Finish,
}

impl CookingPhase {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Prep => "Prep",
            Self::ActiveCook => "Cook",
            Self::SimmerOrBake => "Bake / Simmer",
            Self::Finish => "Serve",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepTimer {
    pub label: String,
    pub seconds: u64,
}

static DURATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(\d+)(?:\s*[-–to]+\s*(\d+))?\s*(hours?|hrs?|hr|minutes?|mins?|min|seconds?|secs?|sec)\b")
        .unwrap()
});

/// Extract actionable countdown timers mentioned inside a cooking direction step.
pub fn extract_step_timers(step: &str) -> Vec<StepTimer> {
    let mut out = Vec::new();
    for caps in DURATION_RE.captures_iter(step) {
        let Ok(lo) = caps[1].parse::<u64>() else { continue };
        let hi = caps
            .get(2)
            .and_then(|m| m.as_str().parse::<u64>().ok());
        let val = hi.unwrap_or(lo);
        let unit = caps[3].to_ascii_lowercase();
        let secs = if unit.starts_with('h') {
            val.saturating_mul(3600)
        } else if unit.starts_with('m') {
            val.saturating_mul(60)
        } else {
            val
        };
        if secs > 0 && secs <= 24 * 3600 {
            out.push(StepTimer {
                label: caps[0].trim().to_string(),
                seconds: secs,
            });
        }
    }
    out
}

/// Heuristic phase classification for a recipe direction step.
pub fn classify_step_phase(step: &str, index: usize, total_steps: usize) -> CookingPhase {
    let lower = step.to_ascii_lowercase();
    if index + 1 == total_steps
        && (lower.contains("serve")
            || lower.contains("garnish")
            || lower.contains("plate")
            || lower.contains("enjoy")
            || lower.contains("rest"))
    {
        return CookingPhase::Finish;
    }
    if lower.contains("bake")
        || lower.contains("roast")
        || lower.contains("simmer")
        || lower.contains("braise")
        || lower.contains("slow cook")
        || lower.contains("marinate")
        || lower.contains("chill")
        || lower.contains("rise")
    {
        return CookingPhase::SimmerOrBake;
    }
    if lower.contains("preheat")
        || lower.contains("chop")
        || lower.contains("dice")
        || lower.contains("mince")
        || lower.contains("slice")
        || lower.contains("whisk")
        || lower.contains("mix")
        || lower.contains("combine")
        || lower.contains("wash")
        || lower.contains("peel")
    {
        return CookingPhase::Prep;
    }
    if lower.contains("serve") || lower.contains("garnish") || lower.contains("drizzle") {
        return CookingPhase::Finish;
    }
    CookingPhase::ActiveCook
}

/// Format seconds cleanly as `MM:SS` or `HH:MM:SS`.
pub fn format_timer_countdown(seconds: u64) -> String {
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_timers_and_phases() {
        let timers = extract_step_timers("Simmer covered for 15-20 minutes, then rest 5 min.");
        assert_eq!(timers.len(), 2);
        assert_eq!(timers[0].seconds, 1200);
        assert_eq!(timers[1].seconds, 300);
        assert_eq!(
            classify_step_phase("Preheat oven to 400F and dice onions", 0, 4),
            CookingPhase::Prep
        );
        assert_eq!(
            classify_step_phase("Bake for 25 minutes until golden", 2, 4),
            CookingPhase::SimmerOrBake
        );
        assert_eq!(
            classify_step_phase("Garnish with basil and serve warm", 3, 4),
            CookingPhase::Finish
        );
        assert_eq!(format_timer_countdown(125), "02:05");
    }
}
