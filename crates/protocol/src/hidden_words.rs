//! Subscribable Mute Sets (`kind 30029` + `kind 10026`) & Pure-Rust Aho-Corasick Hidden Words Matcher
//!
//! Enforces strict subscriber safety guardrails:
//! - Every word is trimmed & lowercased; words shorter than [`MIN_WORD_UTF16_LEN`] (3 UTF-16 code units) are ignored.
//! - Each subscribed `30029` set is capped at [`MAX_WORDS_PER_SET`] (1,000 words).
//! - Subscribed sets are applied in subscription order up to [`MAX_TOTAL_SUBSCRIBED_WORDS`] (5,000 words total);
//!   if adding a set would exceed 5,000, that set and subsequent sets are skipped cleanly.
//! - User's personal `kind 10000` muted words never count toward the 5,000-word subscribed budget.
//! - Unrecognized `p`/`t`/`e` tags on a `kind 30029` set are carried forward untouched on edit.
use nostr::event::Event;
use std::collections::{BTreeMap, HashSet, VecDeque};

pub const KIND_MUTE_SET: u16 = 30029;
pub const KIND_SUBSCRIBED_MUTE_SETS: u16 = 10026;
pub const MIN_WORD_UTF16_LEN: usize = 3;
pub const MAX_WORDS_PER_SET: usize = 1000;
pub const MAX_TOTAL_SUBSCRIBED_WORDS: usize = 5000;

/// Parsed shareable Hidden Words / Mute Set (`kind 30029`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MuteSetRecord {
    pub event_id: String,
    pub pubkey: String,
    pub d_tag: String,
    pub a_tag: String,
    pub title: String,
    pub description: Option<String>,
    pub words: Vec<String>,
    /// Preserves non-`word` / non-metadata tags (`p`, `t`, `e`, etc.) across edits.
    pub extra_tags: Vec<Vec<String>>,
    pub created_at: u64,
}

/// Provenance details returned when a hidden word matches an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenWordMatch {
    pub matched_word: String,
    pub set_title: Option<String>,
    pub curator_pubkey: Option<String>,
    pub set_a_tag: Option<String>,
    pub is_personal: bool,
}

impl HiddenWordMatch {
    /// Human-readable disclosure banner text for hidden posts.
    #[cfg(test)]
    pub fn disclosure_label(&self) -> String {
        if self.is_personal {
            "Contains muted word".to_string()
        } else if let Some(ref title) = self.set_title {
            format!("Hidden by Mute Set: {title}")
        } else {
            "Hidden by subscribed Mute Set".to_string()
        }
    }
}

/// Normalize a muted word and enforce the minimum 3-UTF-16-code-unit safety floor.
pub fn normalize_muted_word(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.encode_utf16().count() < MIN_WORD_UTF16_LEN {
        return None;
    }
    Some(trimmed.to_lowercase())
}

/// Parse a `kind 30029` shareable Mute Set event.
pub fn parse_mute_set_event(event: &Event) -> Option<MuteSetRecord> {
    if event.kind.as_u16() != KIND_MUTE_SET {
        return None;
    }
    let mut d_tag = String::new();
    let mut title = None;
    let mut description = None;
    let mut words = Vec::new();
    let mut seen_words = HashSet::new();
    let mut extra_tags = Vec::new();

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            continue;
        };
        let val = slice.get(1).map(String::as_str).unwrap_or("");
        match name {
            "d" => d_tag = val.to_string(),
            "title" | "name" if title.is_none() && !val.trim().is_empty() => {
                title = Some(val.trim().to_string());
            }
            "description" if description.is_none() && !val.trim().is_empty() => {
                description = Some(val.trim().to_string());
            }
            "word" => {
                if words.len() < MAX_WORDS_PER_SET
                    && let Some(norm) = normalize_muted_word(val)
                    && seen_words.insert(norm.clone())
                {
                    words.push(norm);
                }
            }
            "alt" => {}
            _ => {
                extra_tags.push(slice.to_vec());
            }
        }
    }
    if d_tag.is_empty() {
        return None;
    }
    let pubkey = event.pubkey.to_hex();
    let a_tag = format!("{KIND_MUTE_SET}:{pubkey}:{d_tag}");
    Some(MuteSetRecord {
        event_id: event.id.to_hex(),
        pubkey,
        d_tag: d_tag.clone(),
        a_tag,
        title: title.unwrap_or(d_tag),
        description,
        words,
        extra_tags,
        created_at: event.created_at.as_secs(),
    })
}

/// Extract `30029:` coordinate references from decrypted `kind 10026` subscription tags.
pub fn parse_subscribed_mute_set_coords(tags: &[Vec<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for arr in tags {
        if arr.first().map(String::as_str) == Some("a")
            && let Some(coord) = arr.get(1)
            && coord.starts_with("30029:")
            && seen.insert(coord.clone())
        {
            out.push(coord.clone());
        }
    }
    out
}

/// Node in our pure-Rust compact Aho-Corasick automaton (char-keyed for Unicode safety).
#[derive(Clone, Debug, Default)]
struct AcNode {
    next: BTreeMap<char, usize>,
    fail: usize,
    output: Option<usize>,
}

/// Compiled O(N) case-insensitive multi-pattern hidden-word matcher.
#[derive(Clone, Debug, Default)]
pub struct CompiledHiddenWordIndex {
    nodes: Vec<AcNode>,
    patterns: Vec<HiddenWordMatch>,
    pub active_subscribed_sets: usize,
    pub skipped_sets_over_budget: usize,
    pub total_subscribed_words: usize,
}

impl CompiledHiddenWordIndex {
    /// Compile personal `kind 10000` muted words + ordered subscribed `kind 30029` sets.
    pub fn build<'a>(
        personal_words: impl IntoIterator<Item = &'a str>,
        subscribed_sets: &[MuteSetRecord],
    ) -> Self {
        let mut nodes = vec![AcNode::default()];
        let mut patterns = Vec::new();
        let mut seen_patterns = HashSet::new();

        // 1. Personal `kind 10000` words (never count toward the 5,000-word subscribed cap).
        for raw in personal_words {
            if let Some(norm) = normalize_muted_word(raw)
                && seen_patterns.insert(norm.clone())
            {
                let pat_idx = patterns.len();
                patterns.push(HiddenWordMatch {
                    matched_word: norm.clone(),
                    set_title: None,
                    curator_pubkey: None,
                    set_a_tag: None,
                    is_personal: true,
                });
                insert_pattern(&mut nodes, &norm, pat_idx);
            }
        }

        // 2. Subscribed `kind 30029` sets in subscription order, enforcing strict caps.
        let mut total_subscribed_words = 0usize;
        let mut active_subscribed_sets = 0usize;
        let mut skipped_sets_over_budget = 0usize;
        let mut budget_exhausted = false;

        for set in subscribed_sets {
            if budget_exhausted {
                skipped_sets_over_budget += 1;
                continue;
            }
            let valid_words: Vec<String> = set
                .words
                .iter()
                .filter_map(|w| normalize_muted_word(w))
                .take(MAX_WORDS_PER_SET)
                .collect();
            if total_subscribed_words + valid_words.len() > MAX_TOTAL_SUBSCRIBED_WORDS {
                budget_exhausted = true;
                skipped_sets_over_budget += 1;
                continue;
            }
            total_subscribed_words += valid_words.len();
            active_subscribed_sets += 1;
            for word in valid_words {
                if seen_patterns.insert(word.clone()) {
                    let pat_idx = patterns.len();
                    patterns.push(HiddenWordMatch {
                        matched_word: word.clone(),
                        set_title: Some(set.title.clone()),
                        curator_pubkey: Some(set.pubkey.clone()),
                        set_a_tag: Some(set.a_tag.clone()),
                        is_personal: false,
                    });
                    insert_pattern(&mut nodes, &word, pat_idx);
                }
            }
        }

        build_failure_links(&mut nodes);

        Self {
            nodes,
            patterns,
            active_subscribed_sets,
            skipped_sets_over_budget,
            total_subscribed_words,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Scan `text` and `hashtags` in a single O(N) pass, returning the first matched rule & provenance.
    pub fn find_first_match(&self, text: &str, hashtags: &[String]) -> Option<&HiddenWordMatch> {
        if self.patterns.is_empty() {
            return None;
        }
        if let Some(m) = self.scan_str(text) {
            return Some(m);
        }
        for tag in hashtags {
            if let Some(m) = self.scan_str(tag) {
                return Some(m);
            }
        }
        None
    }

    fn scan_str(&self, input: &str) -> Option<&HiddenWordMatch> {
        if input.is_empty() {
            return None;
        }
        let mut state = 0usize;
        for ch in input.chars().flat_map(char::to_lowercase) {
            while state != 0 && !self.nodes[state].next.contains_key(&ch) {
                state = self.nodes[state].fail;
            }
            if let Some(&next_state) = self.nodes[state].next.get(&ch) {
                state = next_state;
            }
            if let Some(pat_idx) = self.nodes[state].output {
                return self.patterns.get(pat_idx);
            }
        }
        None
    }
}

fn insert_pattern(nodes: &mut Vec<AcNode>, word: &str, pat_idx: usize) {
    let mut curr = 0usize;
    for ch in word.chars() {
        let next_idx = if let Some(&idx) = nodes[curr].next.get(&ch) {
            idx
        } else {
            let idx = nodes.len();
            nodes.push(AcNode::default());
            nodes[curr].next.insert(ch, idx);
            idx
        };
        curr = next_idx;
    }
    if nodes[curr].output.is_none() {
        nodes[curr].output = Some(pat_idx);
    }
}

fn build_failure_links(nodes: &mut [AcNode]) {
    let mut queue = VecDeque::new();
    let root_children: Vec<usize> = nodes[0].next.values().copied().collect();
    for child in root_children {
        nodes[child].fail = 0;
        queue.push_back(child);
    }
    while let Some(curr) = queue.pop_front() {
        let transitions: Vec<(char, usize)> = nodes[curr]
            .next
            .iter()
            .map(|(&ch, &next)| (ch, next))
            .collect();
        for (ch, next_state) in transitions {
            let mut fail = nodes[curr].fail;
            while fail != 0 && !nodes[fail].next.contains_key(&ch) {
                fail = nodes[fail].fail;
            }
            let target_fail = nodes[fail].next.get(&ch).copied().unwrap_or(0);
            nodes[next_state].fail = target_fail;
            if nodes[next_state].output.is_none() {
                nodes[next_state].output = nodes[target_fail].output;
            }
            queue.push_back(next_state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;

    #[test]
    fn enforces_three_utf16_unit_floor_and_parses_30029_preserving_extra_tags() {
        assert!(normalize_muted_word("ok").is_none());
        assert!(normalize_muted_word("  a ").is_none());
        assert_eq!(normalize_muted_word("  ScamCoin "), Some("scamcoin".to_string()));

        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_MUTE_SET), "")
            .tags([
                Tag::identifier("spam-pack"),
                Tag::custom("title", ["Airdrop Spam"]),
                Tag::custom("word", ["hi"]), // too short -> ignored
                Tag::custom("word", ["claim-airdrop.xyz"]),
                Tag::custom("t", ["spam"]), // preserved in extra_tags
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_mute_set_event(&ev).expect("parsed 30029");
        assert_eq!(parsed.title, "Airdrop Spam");
        assert_eq!(parsed.words, vec!["claim-airdrop.xyz"]);
        assert_eq!(parsed.extra_tags, vec![vec!["t".to_string(), "spam".to_string()]]);
    }

    #[test]
    fn enforces_5000_word_subscribed_budget_while_exempting_personal_words() {
        let make_set = |id: &str, count: usize| MuteSetRecord {
            event_id: format!("ev-{id}"),
            pubkey: "aa".repeat(32),
            d_tag: id.to_string(),
            a_tag: format!("30029:{}:{id}", "aa".repeat(32)),
            title: format!("Pack {id}"),
            description: None,
            words: (0..count).map(|i| format!("{id}-word-{i:04}")).collect(),
            extra_tags: vec![],
            created_at: 100,
        };
        let sets = vec![
            make_set("s1", 1000),
            make_set("s2", 1000),
            make_set("s3", 1000),
            make_set("s4", 1000),
            make_set("s5", 1000),
            make_set("s6", 10), // exceeds 5,000 -> skipped!
        ];
        let personal = ["my-personal-mute"];
        let idx = CompiledHiddenWordIndex::build(personal.iter().copied(), &sets);
        assert_eq!(idx.active_subscribed_sets, 5);
        assert_eq!(idx.skipped_sets_over_budget, 1);
        assert_eq!(idx.total_subscribed_words, 5000);

        let m_personal = idx
            .find_first_match("Check out MY-PERSONAL-MUTE here", &[])
            .expect("personal match");
        assert!(m_personal.is_personal);

        let m_sub = idx
            .find_first_match("hello s3-word-0420 world", &[])
            .expect("subscribed match");
        assert!(!m_sub.is_personal);
        assert_eq!(m_sub.set_title.as_deref(), Some("Pack s3"));
        assert_eq!(m_sub.disclosure_label(), "Hidden by Mute Set: Pack s3");

        assert!(idx.find_first_match("s6-word-0001 should not match", &[]).is_none());
    }
}
