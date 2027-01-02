//! Experimental zap polls (kind 6969): wire-format parsing and bounds/status checks.

use crate::sort::CompactSortExt;
use crate::event::{tag_lists, tag_value};
use nostr::event::{Event, EventBuilder, EventId, Kind, Tag};
use std::collections::{HashMap, HashSet};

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

/// One NIP-57-verified vote extracted from a kind-9735 receipt by `services::aggregation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapPollVote {
    pub receipt_id: EventId,
    pub amount_msats: u64,
    pub option: u32,
    pub created_at: u64,
}

/// Verified millisatoshi total for one declared option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionTally {
    pub index: u32,
    pub amount_msats: u64,
}

/// Pure reduction of verified zap votes against a [`ZapPoll`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapPollTally {
    pub options: Vec<OptionTally>,
    pub total_msats: u64,
    pub invalid_option_msats: u64,
    pub out_of_bounds_msats: u64,
    pub rejected: usize,
    pub pending: usize,
    pub truncated: bool,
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
        options.sort_compact_by_key(|o| o.index);

        let value_minimum = tag_value(event, "value_minimum").and_then(|v| v.parse::<u64>().ok());
        let value_maximum = tag_value(event, "value_maximum").and_then(|v| v.parse::<u64>().ok());
        if let (Some(min), Some(max)) = (value_minimum, value_maximum)
            && min > max {
                return None;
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
    pub fn accepts_msats(&self, amount_msats: u64) -> bool {
        if amount_msats == 0 {
            return false;
        }
        let amt = u128::from(amount_msats);
        if let Some(min) = self.value_minimum
            && amt < u128::from(min) * 1_000 {
                return false;
            }
        if let Some(max) = self.value_maximum
            && amt > u128::from(max) * 1_000 {
                return false;
            }
        true
    }

    /// Whether a vote of `amount_sats` is strictly positive and within bounds.
    pub fn accepts(&self, amount_sats: u64) -> bool {
        if amount_sats == 0 {
            return false;
        }
        let amt = u128::from(amount_sats) * 1_000;
        if let Some(min) = self.value_minimum
            && amt < u128::from(min) * 1_000 {
                return false;
            }
        if let Some(max) = self.value_maximum
            && amt > u128::from(max) * 1_000 {
                return false;
            }
        true
    }

    /// Whether a verified vote qualifies to be counted in this poll:
    /// submitted at or before `closed_at` (when set), targeting a declared
    /// option, and within `[value_minimum, value_maximum]`.
    pub fn counts_vote(&self, vote: &ZapPollVote) -> bool {
        if self.closed_at.is_some_and(|closed_at| vote.created_at > closed_at) {
            return false;
        }
        self.options.iter().any(|o| o.index == vote.option) && self.accepts_msats(vote.amount_msats)
    }

    /// Reduce NIP-57-verified votes into per-option totals in millisatoshis.
    ///
    /// Deduplicates by `receipt_id`, excludes votes whose `created_at` is
    /// strictly after `closed_at`, excludes undeclared options into
    /// `invalid_option_msats`, and excludes out-of-bounds amounts into
    /// `out_of_bounds_msats`. Repeat verified zaps from one voter accumulate.
    pub fn tally(
        &self,
        votes: impl Iterator<Item = ZapPollVote>,
        rejected: usize,
        pending: usize,
        truncated: bool,
    ) -> ZapPollTally {
        let mut seen_receipts: HashSet<EventId> = HashSet::new();
        let mut per_option: HashMap<u32, u64> = self
            .options
            .iter()
            .map(|opt| (opt.index, 0u64))
            .collect();
        let mut total_msats = 0u64;
        let mut invalid_option_msats = 0u64;
        let mut out_of_bounds_msats = 0u64;

        for vote in votes {
            if !seen_receipts.insert(vote.receipt_id) {
                continue;
            }
            if self.closed_at.is_some_and(|closed_at| vote.created_at > closed_at) {
                continue;
            }
            if !per_option.contains_key(&vote.option) {
                invalid_option_msats = invalid_option_msats.saturating_add(vote.amount_msats);
                continue;
            }
            if !self.accepts_msats(vote.amount_msats) {
                out_of_bounds_msats = out_of_bounds_msats.saturating_add(vote.amount_msats);
                continue;
            }
            if let Some(bucket) = per_option.get_mut(&vote.option) {
                *bucket = bucket.saturating_add(vote.amount_msats);
            }
            total_msats = total_msats.saturating_add(vote.amount_msats);
        }

        let options = self
            .options
            .iter()
            .map(|opt| OptionTally {
                index: opt.index,
                amount_msats: per_option.get(&opt.index).copied().unwrap_or(0),
            })
            .collect();

        ZapPollTally {
            options,
            total_msats,
            invalid_option_msats,
            out_of_bounds_msats,
            rejected,
            pending,
            truncated,
        }
    }

    /// Unrounded percentage share of `total_msats` for declared option `index`.
    /// Returns `None` when `total_msats == 0` or `index` is undeclared.
    pub fn share_percent(&self, tally: &ZapPollTally, index: u32) -> Option<f64> {
        if tally.total_msats == 0 {
            return None;
        }
        let option = tally.options.iter().find(|o| o.index == index)?;
        Some((option.amount_msats as f64) * 100.0 / (tally.total_msats as f64))
    }

    /// Exact `u128` consensus-threshold check: `option_msats * 100 >= total_msats * threshold`.
    /// Returns `None` when `consensus_threshold` is absent, `index` is
    /// undeclared, or `total_msats == 0`.
    pub fn reached_threshold(&self, tally: &ZapPollTally, index: u32) -> Option<bool> {
        let threshold = self.consensus_threshold?;
        if tally.total_msats == 0 {
            return None;
        }
        let option = tally.options.iter().find(|o| o.index == index)?;
        Some(
            u128::from(option.amount_msats) * 100
                >= u128::from(tally.total_msats) * u128::from(threshold),
        )
    }
}

/// Validated input parameters for building a kind-6969 zap poll event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZapPollBuildParams {
    pub question: String,
    pub options: Vec<String>,
    pub value_minimum: Option<u64>,
    pub value_maximum: Option<u64>,
    pub consensus_threshold: Option<u8>,
    pub closed_at: Option<u64>,
    pub hashtags: Vec<String>,
}

/// Validate and build an unsigned kind-6969 zap poll [`EventBuilder`].
///
/// Enforces:
/// - Non-empty question (`content`)
/// - Between 2 and 10 non-empty option labels (indexed `0..n`)
/// - Optional `value_minimum` / `value_maximum` strictly positive (`>= 1` sat)
///   and `value_minimum <= value_maximum`
/// - Optional `consensus_threshold` in `1..=100`
pub fn build_zap_poll_event(params: &ZapPollBuildParams) -> Result<EventBuilder, String> {
    let question = params.question.trim();
    if question.is_empty() {
        return Err("Poll question cannot be empty".to_string());
    }
    if params.options.len() < 2 {
        return Err("Zap poll must have at least 2 options".to_string());
    }
    if params.options.len() > 10 {
        return Err("Zap poll cannot have more than 10 options".to_string());
    }
    if let Some(min) = params.value_minimum
        && min == 0 {
            return Err("Minimum sats must be at least 1".to_string());
        }
    if let Some(max) = params.value_maximum
        && max == 0 {
            return Err("Maximum sats must be at least 1".to_string());
        }
    if let (Some(min), Some(max)) = (params.value_minimum, params.value_maximum)
        && min > max {
            return Err("Minimum sats cannot exceed maximum sats".to_string());
        }
    if let Some(pct) = params.consensus_threshold
        && (pct == 0 || pct > 100) {
            return Err("Consensus threshold must be between 1 and 100".to_string());
        }

    let mut tags: Vec<Tag> = Vec::with_capacity(params.options.len() + 4 + params.hashtags.len());
    for (idx, raw_label) in params.options.iter().enumerate() {
        let label = raw_label.trim();
        if label.is_empty() {
            return Err(format!("Poll option #{} cannot be empty", idx));
        }
        tags.push(Tag::custom("poll_option", [idx.to_string(), label.to_string()]));
    }
    if let Some(min) = params.value_minimum {
        tags.push(Tag::custom("value_minimum", [min.to_string()]));
    }
    if let Some(max) = params.value_maximum {
        tags.push(Tag::custom("value_maximum", [max.to_string()]));
    }
    if let Some(pct) = params.consensus_threshold {
        tags.push(Tag::custom("consensus_threshold", [pct.to_string()]));
    }
    if let Some(ts) = params.closed_at {
        tags.push(Tag::custom("closed_at", [ts.to_string()]));
    }
    for hashtag in &params.hashtags {
        let cleaned = hashtag.trim().trim_start_matches('#');
        if !cleaned.is_empty() {
            tags.push(Tag::hashtag(cleaned));
        }
    }

    Ok(EventBuilder::new(Kind::Custom(KIND_ZAP_POLL), question).tags(tags))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind, Tag};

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

    fn receipt_id(byte: u8) -> EventId {
        EventId::from_byte_array([byte; 32])
    }

    fn two_option_poll(
        min: Option<u64>,
        max: Option<u64>,
        consensus_threshold: Option<u8>,
    ) -> ZapPoll {
        ZapPoll {
            options: vec![
                ZapPollOption {
                    index: 0,
                    label: "Yes".to_string(),
                },
                ZapPollOption {
                    index: 1,
                    label: "No".to_string(),
                },
            ],
            value_minimum: min,
            value_maximum: max,
            consensus_threshold,
            closed_at: None,
        }
    }

    /// T4: `tally` enforces all four bound cases at exact millisat edges and
    /// tracks excluded out-of-bounds amounts in `out_of_bounds_msats`.
    #[test]
    fn t4_tally_bound_edges_and_out_of_bounds() {
        // Neither bound (must still be > 0)
        let unbounded = two_option_poll(None, None, None);
        let t = unbounded.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 0, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 1, option: 0, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(t.total_msats, 1);
        assert_eq!(t.out_of_bounds_msats, 0);

        // Min only (21 sats = 21_000 msats)
        let min_only = two_option_poll(Some(21), None, None);
        let t = min_only.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 20_999, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 21_000, option: 0, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(t.total_msats, 21_000);
        assert_eq!(t.out_of_bounds_msats, 20_999);

        // Max only (100 sats = 100_000 msats)
        let max_only = two_option_poll(None, Some(100), None);
        let t = max_only.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 100_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 100_001, option: 1, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(t.total_msats, 100_000);
        assert_eq!(t.out_of_bounds_msats, 100_001);

        // Both bounds (21..=100 sats)
        let both = two_option_poll(Some(21), Some(100), None);
        let t = both.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 20_999, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 21_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(3), amount_msats: 100_000, option: 1, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(4), amount_msats: 100_001, option: 1, created_at: 100 },
            ]
            .into_iter(),
            1,
            2,
            true,
        );
        assert_eq!(t.total_msats, 121_000);
        assert_eq!(t.out_of_bounds_msats, 121_000);
        assert_eq!(t.options[0].amount_msats, 21_000);
        assert_eq!(t.options[1].amount_msats, 100_000);
        assert_eq!((t.rejected, t.pending, t.truncated), (1, 2, true));
    }

    /// T5: Undeclared option is excluded from `total_msats` and recorded in `invalid_option_msats`.
    #[test]
    fn t5_tally_excludes_undeclared_option() {
        let poll = two_option_poll(None, None, None);
        let t = poll.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 50_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 75_000, option: 99, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(t.total_msats, 50_000);
        assert_eq!(t.invalid_option_msats, 75_000);
    }

    /// T6: Repeated `receipt_id` counts once; two distinct receipts accumulate.
    #[test]
    fn t6_tally_dedups_receipt_id_and_accumulates_distinct_receipts() {
        let poll = two_option_poll(Some(21), Some(21), None);
        let t = poll.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 21_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 21_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 21_000, option: 0, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(t.total_msats, 42_000);
        assert_eq!(t.options[0].amount_msats, 42_000);
    }

    /// T6b: Votes submitted strictly after `closed_at` are excluded from `tally` and `counts_vote`.
    #[test]
    fn t6b_tally_excludes_post_close_votes() {
        let mut poll = two_option_poll(None, None, None);
        poll.closed_at = Some(500);
        let on_time = ZapPollVote { receipt_id: receipt_id(1), amount_msats: 21_000, option: 0, created_at: 500 };
        let late = ZapPollVote { receipt_id: receipt_id(2), amount_msats: 100_000, option: 1, created_at: 501 };
        assert!(poll.counts_vote(&on_time));
        assert!(!poll.counts_vote(&late));
        let t = poll.tally(vec![on_time, late].into_iter(), 0, 0, false);
        assert_eq!(t.total_msats, 21_000);
        assert_eq!(t.options[0].amount_msats, 21_000);
        assert_eq!(t.options[1].amount_msats, 0);
    }

    /// T7: `share_percent` returns `None` when `total_msats == 0` or undeclared
    /// index, and exact raw `f64` otherwise.
    #[test]
    fn t7_share_percent_cases() {
        let poll = two_option_poll(None, None, None);
        let empty = poll.tally(std::iter::empty(), 0, 0, false);
        assert_eq!(poll.share_percent(&empty, 0), None);

        let t = poll.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 25_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 75_000, option: 1, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(poll.share_percent(&t, 0), Some(25.0));
        assert_eq!(poll.share_percent(&t, 1), Some(75.0));
        assert_eq!(poll.share_percent(&t, 42), None);
    }

    /// T8: `reached_threshold` performs exact `u128` boundary comparisons and
    /// returns `None` when threshold is absent, index undeclared, or total is 0.
    #[test]
    fn t8_reached_threshold_exact_boundaries() {
        let no_thresh = two_option_poll(None, None, None);
        let t0 = no_thresh.tally(
            vec![ZapPollVote { receipt_id: receipt_id(1), amount_msats: 100_000, option: 0, created_at: 100 }].into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(no_thresh.reached_threshold(&t0, 0), None);

        let half = two_option_poll(None, None, Some(50));
        let empty = half.tally(std::iter::empty(), 0, 0, false);
        assert_eq!(half.reached_threshold(&empty, 0), None);

        // 49_996 / 100_000 = 49.996% < 50% -> Some(false); 50_004 / 100_000 > 50% -> Some(true)
        let just_below = half.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 49_996, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 50_004, option: 1, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(half.reached_threshold(&just_below, 0), Some(false));
        assert_eq!(half.reached_threshold(&just_below, 1), Some(true));
        assert_eq!(half.reached_threshold(&just_below, 9), None);

        // Exact 50% boundary -> Some(true)
        let exact = half.tally(
            vec![
                ZapPollVote { receipt_id: receipt_id(1), amount_msats: 50_000, option: 0, created_at: 100 },
                ZapPollVote { receipt_id: receipt_id(2), amount_msats: 50_000, option: 1, created_at: 100 },
            ]
            .into_iter(),
            0,
            0,
            false,
        );
        assert_eq!(half.reached_threshold(&exact, 0), Some(true));
    }

    #[test]
    fn builder_roundtrips_through_from_event() {
        let keys = Keys::generate();
        let params = ZapPollBuildParams {
            question: "Best Bitcoin scaling layer?".to_string(),
            options: vec!["Lightning".to_string(), "Cashu".to_string(), "Ark".to_string()],
            value_minimum: Some(21),
            value_maximum: Some(2100),
            consensus_threshold: Some(66),
            closed_at: Some(1_800_000_000),
            hashtags: vec!["bitcoin".to_string(), "#nostr".to_string()],
        };
        let event = build_zap_poll_event(&params)
            .expect("valid build")
            .finalize(&keys)
            .unwrap();
        assert_eq!(event.kind.as_u16(), KIND_ZAP_POLL);
        assert_eq!(event.content, "Best Bitcoin scaling layer?");
        let parsed = ZapPoll::from_event(&event).expect("roundtrip parse");
        assert_eq!(parsed.options.len(), 3);
        assert_eq!(parsed.options[0], ZapPollOption { index: 0, label: "Lightning".to_string() });
        assert_eq!(parsed.options[1], ZapPollOption { index: 1, label: "Cashu".to_string() });
        assert_eq!(parsed.options[2], ZapPollOption { index: 2, label: "Ark".to_string() });
        assert_eq!(parsed.value_minimum, Some(21));
        assert_eq!(parsed.value_maximum, Some(2100));
        assert_eq!(parsed.consensus_threshold, Some(66));
        assert_eq!(parsed.closed_at, Some(1_800_000_000));
        let t_tags: Vec<String> = event
            .tags
            .iter()
            .filter_map(|t| {
                let s = t.as_slice();
                (s.first().map(|v| v.as_str()) == Some("t")).then(|| s.get(1).cloned()).flatten()
            })
            .collect();
        assert_eq!(t_tags, vec!["bitcoin", "nostr"]);
    }

    #[test]
    fn builder_rejects_invalid_params() {
        let valid = ZapPollBuildParams {
            question: "Question?".to_string(),
            options: vec!["Yes".to_string(), "No".to_string()],
            value_minimum: None,
            value_maximum: None,
            consensus_threshold: None,
            closed_at: None,
            hashtags: vec![],
        };
        assert!(build_zap_poll_event(&ZapPollBuildParams { question: "   ".into(), ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { options: vec!["Only one".into()], ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { options: (0..11).map(|i| format!("Opt {i}")).collect(), ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { options: vec!["Yes".into(), " ".into()], ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { value_minimum: Some(0), ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { value_maximum: Some(0), ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { value_minimum: Some(500), value_maximum: Some(100), ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { consensus_threshold: Some(0), ..valid.clone() }).is_err());
        assert!(build_zap_poll_event(&ZapPollBuildParams { consensus_threshold: Some(101), ..valid }).is_err());
    }
}
