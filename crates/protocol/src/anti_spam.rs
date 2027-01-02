//! Pure client-side anti-spam classification for untrusted / out-of-network events:
//! - Hashtag stuffing (`#t` tag spam)
//! - Reply/mention spraying (excessive `p` tags)
//! - Copy-paste duplicate campaign detection across distinct untrusted authors

use nostr::event::Event;
use std::collections::{HashMap, HashSet, VecDeque};

/// Default threshold for hashtag stuffing on untrusted notes.
pub const MAX_UNTRUSTED_HASHTAGS: usize = 12;
/// Default threshold for mention spraying (`p` tags) on untrusted notes.
pub const MAX_UNTRUSTED_MENTIONS: usize = 25;
/// Distinct untrusted authors posting identical normalized text before flagging duplicate spam.
pub const DUPLICATE_SPAM_AUTHORS_THRESHOLD: usize = 3;
/// Minimum normalized body length considered for cross-author duplicate detection
/// (avoids flagging short greetings like `"gm"` or `"thanks"`).
pub const MIN_DUPLICATE_BODY_CHARS: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpamVerdict {
    Clean,
    HashtagStuffing { count: usize },
    ExcessiveMentions { count: usize },
    DuplicateCampaign { authors: usize },
}

impl SpamVerdict {
    pub fn is_spam(&self) -> bool {
        !matches!(self, Self::Clean)
    }

    pub fn is_clean(&self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Maximum distinct author pubkeys tracked per normalized-body hash so a
/// botnet spraying thousands of keys cannot grow a single `HashSet` unboundedly.
const MAX_AUTHORS_PER_BODY_HASH: usize = DUPLICATE_SPAM_AUTHORS_THRESHOLD * 4;

/// Bounded sliding window tracking normalized note bodies seen from distinct
/// untrusted pubkeys to catch coordinated copy-paste spam bursts.
#[derive(Clone, Debug)]
pub struct DuplicateSpamWindow {
    cap: usize,
    order: VecDeque<u64>,
    seen_authors: HashMap<u64, HashSet<String>>,
}

impl Default for DuplicateSpamWindow {
    fn default() -> Self {
        Self::new(512)
    }
}

impl DuplicateSpamWindow {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(16);
        Self {
            cap,
            order: VecDeque::with_capacity(cap),
            seen_authors: HashMap::with_capacity(cap),
        }
    }

    /// Observe `(author_hex, normalized_body)` and return the count of distinct
    /// authors seen posting this normalized body (capped at [`MAX_AUTHORS_PER_BODY_HASH`]).
    pub fn observe(&mut self, author_hex: &str, normalized_body: &str) -> usize {
        if normalized_body.chars().count() < MIN_DUPLICATE_BODY_CHARS {
            return 1;
        }
        let hash = fnv1a_64(normalized_body.as_bytes());
        if !self.seen_authors.contains_key(&hash) {
            if self.order.len() >= self.cap
                && let Some(evicted) = self.order.pop_front() {
                    self.seen_authors.remove(&evicted);
                }
            self.order.push_back(hash);
        }
        let authors = self.seen_authors.entry(hash).or_default();
        if authors.len() < MAX_AUTHORS_PER_BODY_HASH {
            authors.insert(author_hex.to_string());
        }
        authors.len()
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.seen_authors.clear();
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn normalize_for_duplicate_check(content: &str) -> String {
    content
        .split_whitespace()
        .map(|tok| tok.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase())
        .filter(|tok| !tok.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Classify an event for spam signals.
///
/// Trusted authors (`is_trusted == true`, i.e. self or inside local WoT) are
/// always returned as [`SpamVerdict::Clean`].
pub fn classify_spam(
    event: &Event,
    is_trusted: bool,
    window: &mut DuplicateSpamWindow,
) -> SpamVerdict {
    if is_trusted {
        return SpamVerdict::Clean;
    }
    let mut hashtag_count = 0usize;
    let mut mention_count = 0usize;
    for tag in event.tags.iter() {
        match tag.kind() {
            "t" => hashtag_count += 1,
            "p" => mention_count += 1,
            _ => {}
        }
    }
    if hashtag_count > MAX_UNTRUSTED_HASHTAGS {
        return SpamVerdict::HashtagStuffing {
            count: hashtag_count,
        };
    }
    if mention_count > MAX_UNTRUSTED_MENTIONS {
        return SpamVerdict::ExcessiveMentions {
            count: mention_count,
        };
    }
    let normalized = normalize_for_duplicate_check(&event.content);
    let authors = window.observe(&event.pubkey.to_hex(), &normalized);
    if authors >= DUPLICATE_SPAM_AUTHORS_THRESHOLD {
        return SpamVerdict::DuplicateCampaign { authors };
    }
    SpamVerdict::Clean
}

/// Returns `true` when an untrusted reply arrived faster than `threshold_secs`
/// after its parent event (a common automated reply-bot signature).
///
/// Returns `true` only when `threshold_secs > 0`, `!is_trusted_or_followed`,
/// `reply_created_at >= parent_created_at`, and
/// `reply_created_at - parent_created_at < u64::from(threshold_secs)`.
pub fn is_too_fast_reply(
    reply_created_at: u64,
    parent_created_at: u64,
    is_trusted_or_followed: bool,
    threshold_secs: u16,
) -> bool {
    threshold_secs > 0
        && !is_trusted_or_followed
        && reply_created_at >= parent_created_at
        && reply_created_at - parent_created_at < u64::from(threshold_secs)
}

/// Returns `true` when an event with `report_count` distinct follow-authored
/// NIP-56 reports meets or exceeds the auto-collapse `threshold`.
///
/// A `threshold` of `0` disables auto-collapse (warning banner only).
pub fn should_auto_collapse_reported(report_count: usize, threshold: u8) -> bool {
    threshold > 0 && report_count >= usize::from(threshold)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;

    #[test]
    fn detects_hashtag_stuffing_on_untrusted_but_exempts_trusted() {
        let keys = Keys::generate();
        let tags: Vec<Tag> = (0..15).map(|i| Tag::hashtag(format!("tag{i}"))).collect();
        let ev = EventBuilder::new(Kind::TextNote, "buy now")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let mut window = DuplicateSpamWindow::default();
        assert_eq!(
            classify_spam(&ev, false, &mut window),
            SpamVerdict::HashtagStuffing { count: 15 }
        );
        assert_eq!(classify_spam(&ev, true, &mut window), SpamVerdict::Clean);
    }

    #[test]
    fn detects_duplicate_campaign_across_distinct_authors_only() {
        let mut window = DuplicateSpamWindow::default();
        let body = "Claim your free airdrop right now at spam-link-dot-example before it expires!";
        let ev1 = EventBuilder::new(Kind::TextNote, body)
            .finalize(&Keys::generate())
            .unwrap();
        let ev2 = EventBuilder::new(Kind::TextNote, body)
            .finalize(&Keys::generate())
            .unwrap();
        let ev3 = EventBuilder::new(Kind::TextNote, body)
            .finalize(&Keys::generate())
            .unwrap();
        assert_eq!(classify_spam(&ev1, false, &mut window), SpamVerdict::Clean);
        assert_eq!(classify_spam(&ev2, false, &mut window), SpamVerdict::Clean);
        assert_eq!(
            classify_spam(&ev3, false, &mut window),
            SpamVerdict::DuplicateCampaign { authors: 3 }
        );
    }

    #[test]
    fn fast_reply_filter_respects_threshold_trust_and_clock_skew() {
        // Disabled (`threshold == 0`) never triggers.
        assert!(!is_too_fast_reply(1_000, 1_000, false, 0));

        // Untrusted replies strictly faster than threshold are flagged.
        assert!(is_too_fast_reply(1_000, 1_000, false, 5));
        assert!(is_too_fast_reply(1_004, 1_000, false, 5));

        // Exact boundary (`delta == threshold`) and slower replies are allowed.
        assert!(!is_too_fast_reply(1_005, 1_000, false, 5));
        assert!(!is_too_fast_reply(1_050, 1_000, false, 5));

        // Trusted / followed accounts are always exempt.
        assert!(!is_too_fast_reply(1_000, 1_000, true, 15));
        assert!(!is_too_fast_reply(1_002, 1_000, true, 15));

        // Clock-skewed reply timestamp predating parent must not underflow or trigger.
        assert!(!is_too_fast_reply(995, 1_000, false, 10));
    }

    #[test]
    fn auto_collapse_reported_handles_banner_only_and_thresholds() {
        assert!(!should_auto_collapse_reported(0, 0));
        assert!(!should_auto_collapse_reported(10, 0));

        assert!(!should_auto_collapse_reported(0, 1));
        assert!(should_auto_collapse_reported(1, 1));

        assert!(!should_auto_collapse_reported(1, 2));
        assert!(should_auto_collapse_reported(2, 2));
        assert!(should_auto_collapse_reported(5, 3));
        assert!(!should_auto_collapse_reported(4, 5));
        assert!(should_auto_collapse_reported(5, 5));
    }
}
