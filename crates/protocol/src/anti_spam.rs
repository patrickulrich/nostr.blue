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
}
