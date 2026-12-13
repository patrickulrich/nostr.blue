//! Experimental zap polls (kind 6969): wire-format parsing and bounds/status checks.

use crate::utils::event::{tag_lists, tag_value};
use nostr::event::Event;
use std::collections::HashSet;

/// Event kind for zap polls.
pub const KIND_ZAP_POLL: u16 = 6969;

/// Millisecond threshold above which `closed_at` is normalized to Unix seconds.
const CLOSED_AT_MILLIS_THRESHOLD: u64 = 3_000_000_000;

/// One declared option of a zap poll (`["poll_option", "<index>", "<label>"]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapPollOption {
    pub index: u32,
    pub label: String,
}

/// Parsed zap poll metadata. The poll question is `event.content`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapPoll {
    pub options: Vec<ZapPollOption>,
    pub value_minimum: Option<u64>,
    pub value_maximum: Option<u64>,
    pub consensus_threshold: Option<u8>,
    pub closed_at: Option<u64>,
}

impl ZapPoll {
    /// Parse a kind-6969 zap poll event.
    ///
    /// Returns `None` when the kind does not match `KIND_ZAP_POLL`, when no
    /// `poll_option` tags are present, when any option's index fails to parse
    /// as `u32` or its label is empty, when two options share an index, or
    /// when both `value_minimum` and `value_maximum` parse and
    /// `minimum > maximum`.
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind.as_u16() != KIND_ZAP_POLL {
            return None;
        }

        let raw_options = tag_lists(event, "poll_option");
        if raw_options.is_empty() {
            return None;
        }

        let mut seen_indices = HashSet::with_capacity(raw_options.len());
        let mut options = Vec::with_capacity(raw_options.len());
        for fields in raw_options {
            let index_str = fields.first()?;
            let label = fields.get(1)?;
            let index = index_str.trim().parse::<u32>().ok()?;
            if label.trim().is_empty() {
                return None;
            }
            if !seen_indices.insert(index) {
                return None;
            }
            options.push(ZapPollOption {
                index,
                label: label.clone(),
            });
        }
        options.sort_by_key(|o| o.index);

        let value_minimum = tag_value(event, "value_minimum").and_then(|v| v.parse::<u64>().ok());
        let value_maximum = tag_value(event, "value_maximum").and_then(|v| v.parse::<u64>().ok());
        if let (Some(min), Some(max)) = (value_minimum, value_maximum) {
            if min > max {
                return None;
            }
        }

        let consensus_threshold = tag_value(event, "consensus_threshold")
            .and_then(|v| v.parse::<u8>().ok())
            .filter(|&pct| pct <= 100);

        let closed_at = tag_value(event, "closed_at")
            .and_then(|v| v.parse::<u64>().ok())
            .map(|ts| {
                if ts > CLOSED_AT_MILLIS_THRESHOLD {
                    ts / 1_000
                } else {
                    ts
                }
            });

        Some(Self {
            options,
            value_minimum,
            value_maximum,
            consensus_threshold,
            closed_at,
        })
    }

    /// Whether this poll is open at `now_secs` (`closed_at` absent or `>= now_secs`).
    pub fn is_open(&self, now_secs: u64) -> bool {
        self.closed_at.is_none_or(|ts| ts >= now_secs)
    }

    /// Whether a vote of `amount_msats` is strictly positive and within the
    /// poll's `[value_minimum, value_maximum]` bounds.
    #[allow(dead_code)]
    pub fn accepts_msats(&self, amount_msats: u64) -> bool {
        if amount_msats == 0 {
            return false;
        }
        let amt = u128::from(amount_msats);
        if let Some(min) = self.value_minimum {
            if amt < u128::from(min) * 1_000 {
                return false;
            }
        }
        if let Some(max) = self.value_maximum {
            if amt > u128::from(max) * 1_000 {
                return false;
            }
        }
        true
    }

    /// Whether a vote of `amount_sats` is strictly positive and within bounds.
    #[allow(dead_code)]
    pub fn accepts(&self, amount_sats: u64) -> bool {
        if amount_sats == 0 {
            return false;
        }
        let amt = u128::from(amount_sats) * 1_000;
        if let Some(min) = self.value_minimum {
            if amt < u128::from(min) * 1_000 {
                return false;
            }
        }
        if let Some(max) = self.value_maximum {
            if amt > u128::from(max) * 1_000 {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Kind, Tag};

    fn build_event(kind: Kind, tags: Vec<Tag>) -> Event {
        let keys = Keys::generate();
        EventBuilder::new(kind, "Which option?")
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    fn poll_option_tag(index: &str, label: &str) -> Tag {
        Tag::custom("poll_option", [index, label])
    }

    /// Z1: `from_event` parses options in ascending index order and all four
    /// optional scalar tags.
    #[test]
    fn z1_parses_options_ascending_and_all_scalar_tags() {
        let event = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![
                poll_option_tag("2", "Second"),
                poll_option_tag("0", "Zero"),
                poll_option_tag("1", "First"),
                Tag::custom("value_minimum", ["21"]),
                Tag::custom("value_maximum", ["2100"]),
                Tag::custom("consensus_threshold", ["66"]),
                Tag::custom("closed_at", ["1700000000"]),
            ],
        );
        let poll = ZapPoll::from_event(&event).expect("valid zap poll");
        assert_eq!(
            poll.options,
            vec![
                ZapPollOption {
                    index: 0,
                    label: "Zero".to_string()
                },
                ZapPollOption {
                    index: 1,
                    label: "First".to_string()
                },
                ZapPollOption {
                    index: 2,
                    label: "Second".to_string()
                },
            ]
        );
        assert_eq!(poll.value_minimum, Some(21));
        assert_eq!(poll.value_maximum, Some(2100));
        assert_eq!(poll.consensus_threshold, Some(66));
        assert_eq!(poll.closed_at, Some(1_700_000_000));
    }

    /// Z2: Rejects wrong kind, missing options, non-u32 index, empty label,
    /// duplicate index, and `value_minimum > value_maximum`; treats unparseable
    /// scalar tags as `None`.
    #[test]
    fn z2_rejects_malformed_and_ignores_unparseable_scalars() {
        // Wrong kind
        let wrong_kind = build_event(Kind::Poll, vec![poll_option_tag("0", "Yes")]);
        assert!(ZapPoll::from_event(&wrong_kind).is_none());

        // No options
        let no_opts = build_event(Kind::Custom(KIND_ZAP_POLL), vec![]);
        assert!(ZapPoll::from_event(&no_opts).is_none());

        // Non-u32 index
        let bad_idx = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![poll_option_tag("abc", "Yes")],
        );
        assert!(ZapPoll::from_event(&bad_idx).is_none());

        // Empty label
        let empty_label = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![poll_option_tag("0", "   ")],
        );
        assert!(ZapPoll::from_event(&empty_label).is_none());

        // Duplicate index
        let dup_idx = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![poll_option_tag("1", "A"), poll_option_tag("1", "B")],
        );
        assert!(ZapPoll::from_event(&dup_idx).is_none());

        // value_minimum > value_maximum
        let inverted = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![
                poll_option_tag("0", "A"),
                Tag::custom("value_minimum", ["500"]),
                Tag::custom("value_maximum", ["100"]),
            ],
        );
        assert!(ZapPoll::from_event(&inverted).is_none());

        // Unparseable scalar tags become None without rejecting the poll
        let bad_scalars = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![
                poll_option_tag("0", "A"),
                Tag::custom("value_minimum", ["oops"]),
                Tag::custom("value_maximum", ["-5"]),
                Tag::custom("consensus_threshold", ["nope"]),
                Tag::custom("closed_at", ["tomorrow"]),
            ],
        );
        let parsed = ZapPoll::from_event(&bad_scalars).expect("unparseable scalars stay None");
        assert_eq!(parsed.value_minimum, None);
        assert_eq!(parsed.value_maximum, None);
        assert_eq!(parsed.consensus_threshold, None);
        assert_eq!(parsed.closed_at, None);
    }

    /// Z3: `closed_at` values above 3,000,000,000 are read as milliseconds and
    /// divided by 1,000.
    #[test]
    fn z3_closed_at_millis_normalized_to_seconds() {
        let event = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![
                poll_option_tag("0", "A"),
                Tag::custom("closed_at", ["1700000000123"]),
            ],
        );
        let poll = ZapPoll::from_event(&event).unwrap();
        assert_eq!(poll.closed_at, Some(1_700_000_000));
    }

    /// Z4: `is_open` before, equal to, and after `closed_at`, and with `None`.
    #[test]
    fn z4_is_open_boundaries() {
        let with_close = ZapPoll {
            options: vec![ZapPollOption {
                index: 0,
                label: "A".to_string(),
            }],
            value_minimum: None,
            value_maximum: None,
            consensus_threshold: None,
            closed_at: Some(1_000),
        };
        assert!(with_close.is_open(999));
        assert!(with_close.is_open(1_000));
        assert!(!with_close.is_open(1_001));

        let no_close = ZapPoll {
            closed_at: None,
            ..with_close
        };
        assert!(no_close.is_open(u64::MAX));
    }

    /// Z5: `accepts` and `accepts_msats` across all four bound combinations,
    /// `value_minimum == Some(0)` rejecting 0, and `u64::MAX` not overflowing.
    #[test]
    fn z5_accepts_bounds_and_overflow_safety() {
        let base = ZapPoll {
            options: vec![ZapPollOption {
                index: 0,
                label: "A".to_string(),
            }],
            value_minimum: None,
            value_maximum: None,
            consensus_threshold: None,
            closed_at: None,
        };

        // Neither bound
        assert!(!base.accepts_msats(0));
        assert!(base.accepts_msats(1));
        assert!(!base.accepts(0));
        assert!(base.accepts(1));

        // Min only (including min == 0)
        let min_zero = ZapPoll {
            value_minimum: Some(0),
            ..base.clone()
        };
        assert!(!min_zero.accepts_msats(0));
        assert!(min_zero.accepts_msats(1));
        assert!(!min_zero.accepts(0));
        assert!(min_zero.accepts(1));

        let min_only = ZapPoll {
            value_minimum: Some(21),
            ..base.clone()
        };
        assert!(!min_only.accepts_msats(20_999));
        assert!(min_only.accepts_msats(21_000));
        assert!(!min_only.accepts(20));
        assert!(min_only.accepts(21));

        // Max only
        let max_only = ZapPoll {
            value_maximum: Some(100),
            ..base.clone()
        };
        assert!(!max_only.accepts_msats(0));
        assert!(max_only.accepts_msats(1));
        assert!(max_only.accepts_msats(100_000));
        assert!(!max_only.accepts_msats(100_001));
        assert!(max_only.accepts(100));
        assert!(!max_only.accepts(101));

        // Both bounds
        let both = ZapPoll {
            value_minimum: Some(21),
            value_maximum: Some(100),
            ..base.clone()
        };
        assert!(!both.accepts_msats(20_999));
        assert!(both.accepts_msats(21_000));
        assert!(both.accepts_msats(100_000));
        assert!(!both.accepts_msats(100_001));

        // u64::MAX bound does not overflow u128 multiplication
        let huge_min = ZapPoll {
            value_minimum: Some(u64::MAX),
            ..base.clone()
        };
        assert!(!huge_min.accepts_msats(u64::MAX));
        assert!(huge_min.accepts(u64::MAX));

        let huge_max = ZapPoll {
            value_maximum: Some(u64::MAX),
            ..base
        };
        assert!(huge_max.accepts_msats(u64::MAX));
        assert!(huge_max.accepts(u64::MAX));
    }

    /// Z6: `consensus_threshold` above 100 is treated as `None`.
    #[test]
    fn z6_consensus_threshold_over_100_is_none() {
        let over = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![
                poll_option_tag("0", "A"),
                Tag::custom("consensus_threshold", ["101"]),
            ],
        );
        assert_eq!(ZapPoll::from_event(&over).unwrap().consensus_threshold, None);

        let exact = build_event(
            Kind::Custom(KIND_ZAP_POLL),
            vec![
                poll_option_tag("0", "A"),
                Tag::custom("consensus_threshold", ["100"]),
            ],
        );
        assert_eq!(
            ZapPoll::from_event(&exact).unwrap().consensus_threshold,
            Some(100)
        );
    }
}
