//! Shared validation, hashtag extraction, relay resolution, and zap-poll
//! parameter parsing shared by `PollNew` and `PollCreatorModal`.

use crate::stores::{auth_store, profiles, relay};
use crate::utils::time::calculate_end_time;
use dioxus::prelude::ReadableExt;
use nostr::types::time::Timestamp;
use once_cell::sync::Lazy;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollFormat {
    /// Standard NIP-88 poll (kind 1068).
    Standard,
    /// Experimental Lightning Zap Poll (kind 6969).
    Zap,
}

static HASHTAG_REGEX: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"#([A-Za-z0-9_]+)").expect("Failed to compile hashtag regex")
});

/// Extract deduplicated ASCII hashtags (max 10, each <= 50 chars) from both
/// the poll question body and the comma-separated additional hashtags input.
pub fn extract_poll_hashtags(question: &str, additional: &str) -> Vec<String> {
    let mut hashtags = HashSet::new();
    for cap in HASHTAG_REGEX.captures_iter(question) {
        if let Some(tag) = cap.get(1) {
            let tag_str = tag.as_str().to_lowercase();
            if tag_str.len() <= 50 {
                hashtags.insert(tag_str);
            }
        }
    }
    for tag in additional.split(',') {
        let cleaned = tag.trim().trim_start_matches('#').to_lowercase();
        if !cleaned.is_empty()
            && cleaned.len() <= 50
            && cleaned
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            hashtags.insert(cleaned);
        }
    }
    let mut out: Vec<String> = hashtags.into_iter().collect();
    out.sort();
    out.truncate(10);
    out
}

/// Resolve the user's configured write relays for poll relay hints.
pub fn user_write_relays() -> Vec<String> {
    relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|m| {
            m.relays
                .iter()
                .filter(|r| r.write)
                .map(|r| r.url.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Check whether the currently authenticated user's cached profile has a
/// Lightning address (`lud16` or `lud06`) required for Zap Poll voting.
pub fn current_user_has_lightning_address() -> Option<bool> {
    let pubkey = auth_store::get_pubkey()?;
    let profile = profiles::get_profile(&pubkey)?;
    let has_lud16 = profile.lud16.as_deref().is_some_and(|s| !s.trim().is_empty());
    let has_lud06 = profile.lud06.as_deref().is_some_and(|s| !s.trim().is_empty());
    Some(has_lud16 || has_lud06)
}

/// Compute and validate the poll end time from preset + custom datetime string.
pub fn validate_poll_end_time(
    preset: &str,
    custom: &str,
) -> Result<Option<Timestamp>, String> {
    let ends_at = calculate_end_time(preset, custom);
    if preset == "custom" && ends_at.is_none() {
        return Err(
            "Invalid or past end time. Please select a future date/time.".to_string(),
        );
    }
    Ok(ends_at)
}

/// Validated optional scalar constraints for a Lightning Zap Poll (kind 6969).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZapPollBounds {
    pub value_minimum: Option<u64>,
    pub value_maximum: Option<u64>,
    pub consensus_threshold: Option<u8>,
}

/// Parse and validate optional Zap Poll scalar parameters from form strings.
pub fn parse_zap_poll_bounds(
    min_str: &str,
    max_str: &str,
    threshold_str: &str,
) -> Result<ZapPollBounds, String> {
    let min = parse_opt_u64(min_str, "Minimum sats")?;
    let max = parse_opt_u64(max_str, "Maximum sats")?;
    let threshold = parse_opt_u8(threshold_str, "Consensus threshold")?;

    if min == Some(0) {
        return Err("Minimum sats must be at least 1".to_string());
    }
    if max == Some(0) {
        return Err("Maximum sats must be at least 1".to_string());
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err("Minimum sats cannot exceed maximum sats".to_string());
        }
    }
    if let Some(pct) = threshold {
        if pct == 0 || pct > 100 {
            return Err("Consensus threshold must be between 1 and 100".to_string());
        }
    }
    Ok(ZapPollBounds {
        value_minimum: min,
        value_maximum: max,
        consensus_threshold: threshold,
    })
}

fn parse_opt_u64(raw: &str, label: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| format!("{label} must be a whole number"))
}

fn parse_opt_u8(raw: &str, label: &str) -> Result<Option<u8>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u8>()
        .map(Some)
        .map_err(|_| format!("{label} must be a whole number between 1 and 100"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_zap_poll_bounds_valid_and_invalid() {
        assert_eq!(
            parse_zap_poll_bounds("", "", "").unwrap(),
            ZapPollBounds::default()
        );
        assert_eq!(
            parse_zap_poll_bounds("21", "2100", "66").unwrap(),
            ZapPollBounds {
                value_minimum: Some(21),
                value_maximum: Some(2100),
                consensus_threshold: Some(66),
            }
        );
        assert!(parse_zap_poll_bounds("0", "", "").is_err());
        assert!(parse_zap_poll_bounds("", "0", "").is_err());
        assert!(parse_zap_poll_bounds("500", "100", "").is_err());
        assert!(parse_zap_poll_bounds("", "", "0").is_err());
        assert!(parse_zap_poll_bounds("", "", "101").is_err());
        assert!(parse_zap_poll_bounds("abc", "", "").is_err());
    }

    #[test]
    fn extract_poll_hashtags_dedups_and_sanitizes() {
        let tags = extract_poll_hashtags("Hello #Bitcoin and #nostr!", "#NOSTR, zap-poll, lightning");
        assert_eq!(tags, vec!["bitcoin", "lightning", "nostr"]);
    }

    #[test]
    fn validate_poll_end_time_rejects_empty_custom() {
        assert!(validate_poll_end_time("custom", "").is_err());
        assert!(validate_poll_end_time("1day", "").unwrap().is_some());
    }
}
