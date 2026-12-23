//! Podcasting 2.0 Nostr Favorites (`kind 10333`) parser, canonical serializer,
//! and anti-data-loss safety guards.
//!
//! Wire format conventions:
//! - Replaceable event `kind 10333` (no `d` tag).
//! - Items are grouped in canonical `["medium", "podcast" | "music" | "musicL"]`
//!   runs (exact casing preserved for cross-client compatibility).
//! - Feed favorites: `["i", "podcast:guid:<feed_guid>"]`.
//! - Episode / track favorites: canonical 3-element
//!   `["i", "podcast:guid:<feed_guid>", "podcast:item:guid:<item_guid>"]`.
//!   Legacy 2-element `["i", "podcast:item:guid:<item_guid>"]` tags are parsed
//!   without data loss and upgraded when the parent feed GUID is known.
//! - Publisher favorites: `["i", "podcast:publisher:guid:<publisher_guid>"]`.
//! - Private mode: `["visibility", "private"]` with NIP-44 encrypted JSON tag
//!   array in `event.content`.
//! - Unrecognized tags are preserved verbatim so foreign client extensions are
//!   never stripped on re-publish.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const KIND_PC20_FAVORITES: u16 = 10333;

/// Retry ladder delays (in seconds) when establishing relay quorum on cold read.
pub const QUORUM_RETRY_DELAYS_SECS: [u64; 3] = [2, 8, 20];

/// Podcasting 2.0 `medium` classification (exact wire casing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Pc20Medium {
    Podcast,
    Music,
    MusicPlaylist,
}

impl Pc20Medium {
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::Podcast => "podcast",
            Self::Music => "music",
            Self::MusicPlaylist => "musicL",
        }
    }

    pub fn from_wire_str(s: &str) -> Option<Self> {
        match s.trim() {
            "podcast" => Some(Self::Podcast),
            "music" => Some(Self::Music),
            "musicL" => Some(Self::MusicPlaylist),
            _ => None,
        }
    }
}

/// Visibility mode for a `kind 10333` document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Pc20Visibility {
    #[default]
    Public,
    Private,
}

/// A single entry inside a `kind 10333` favorites list.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pc20FavoriteItem {
    /// A followed show, music album (`music`), or V4V playlist (`musicL`).
    Feed {
        medium: Pc20Medium,
        feed_guid: String,
    },
    /// A favorited episode or track. `feed_guid` may be `None` when parsed from
    /// a legacy 2-element `["i", "podcast:item:guid:<X>"]` tag.
    Item {
        medium: Pc20Medium,
        feed_guid: Option<String>,
        item_guid: String,
    },
    /// A followed `<podcast:publisher>` artist/network feed.
    Publisher { publisher_guid: String },
}

impl Pc20FavoriteItem {
    /// Canonical identity key used for deduplication and drop checks.
    pub fn identity_key(&self) -> String {
        match self {
            Self::Feed { medium, feed_guid } => {
                format!("feed:{}:{}", medium.as_wire_str(), feed_guid.to_lowercase())
            }
            Self::Item {
                medium,
                feed_guid,
                item_guid,
            } => format!(
                "item:{}:{}:{}",
                medium.as_wire_str(),
                feed_guid.as_deref().unwrap_or("").to_lowercase(),
                item_guid
            ),
            Self::Publisher { publisher_guid } => {
                format!("publisher:{}", publisher_guid.to_lowercase())
            }
        }
    }

    pub fn medium(&self) -> Option<Pc20Medium> {
        match self {
            Self::Feed { medium, .. } | Self::Item { medium, .. } => Some(*medium),
            Self::Publisher { .. } => None,
        }
    }
}

/// Parsed representation of a `kind 10333` document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pc20FavoritesDoc {
    pub visibility: Pc20Visibility,
    pub items: Vec<Pc20FavoriteItem>,
    /// Foreign or unrecognized tags preserved verbatim across edits.
    #[serde(default)]
    pub unknown_tags: Vec<Vec<String>>,
}

impl Pc20FavoritesDoc {
    pub fn insert(&mut self, item: Pc20FavoriteItem) -> bool {
        let key = item.identity_key();
        if self.items.iter().any(|existing| existing.identity_key() == key) {
            return false;
        }
        // If adding a 3-element Item with feed_guid, upgrade any legacy 2-element
        // entry with the same medium + item_guid so we don't duplicate it.
        if let Pc20FavoriteItem::Item {
            medium,
            feed_guid: Some(_),
            item_guid,
        } = &item
        {
            self.items.retain(|existing| {
                !matches!(
                    existing,
                    Pc20FavoriteItem::Item {
                        medium: em,
                        feed_guid: None,
                        item_guid: eg,
                    } if em == medium && eg == item_guid
                )
            });
        }
        self.items.push(item);
        true
    }

    pub fn remove(&mut self, target: &Pc20FavoriteItem) -> bool {
        let before = self.items.len();
        let target_key = target.identity_key();
        self.items.retain(|existing| {
            if existing.identity_key() == target_key {
                return false;
            }
            // Removing an Item by item_guid also clears matching legacy 2-element entries.
            if let (
                Pc20FavoriteItem::Item {
                    medium: tm,
                    item_guid: tg,
                    ..
                },
                Pc20FavoriteItem::Item {
                    medium: em,
                    feed_guid: None,
                    item_guid: eg,
                },
            ) = (target, existing)
                && tm == em
                && tg == eg
            {
                return false;
            }
            true
        });
        self.items.len() != before
    }

    pub fn contains_feed(&self, medium: Pc20Medium, feed_guid: &str) -> bool {
        let needle = feed_guid.trim().to_lowercase();
        self.items.iter().any(|item| {
            matches!(
                item,
                Pc20FavoriteItem::Feed { medium: m, feed_guid: g }
                    if *m == medium && g.to_lowercase() == needle
            )
        })
    }

    pub fn contains_publisher(&self, publisher_guid: &str) -> bool {
        let needle = publisher_guid.trim().to_lowercase();
        self.items.iter().any(|item| {
            matches!(
                item,
                Pc20FavoriteItem::Publisher { publisher_guid: g }
                    if g.to_lowercase() == needle
            )
        })
    }

    pub fn feed_guids(&self, medium: Pc20Medium) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Pc20FavoriteItem::Feed { medium: m, feed_guid } if *m == medium => {
                    Some(feed_guid.clone())
                }
                _ => None,
            })
            .collect()
    }
}

/// Parse a `kind 10333` tag array (either public event tags or decrypted private
/// JSON tags) into a [`Pc20FavoritesDoc`].
pub fn parse_tags(tags: &[Vec<String>]) -> Pc20FavoritesDoc {
    let mut doc = Pc20FavoritesDoc::default();
    let mut active_medium = Pc20Medium::Podcast;
    let mut seen: HashSet<String> = HashSet::new();

    for tag in tags {
        let slices: Vec<&str> = tag.iter().map(String::as_str).collect();
        match slices.as_slice() {
            ["medium", value] => {
                if let Some(m) = Pc20Medium::from_wire_str(value) {
                    active_medium = m;
                } else {
                    doc.unknown_tags.push(tag.clone());
                }
            }
            ["visibility", value] => {
                if value.eq_ignore_ascii_case("private") {
                    doc.visibility = Pc20Visibility::Private;
                } else if value.eq_ignore_ascii_case("public") {
                    doc.visibility = Pc20Visibility::Public;
                } else {
                    doc.unknown_tags.push(tag.clone());
                }
            }
            // Canonical 3-element item favorite: ["i", "podcast:guid:<F>", "podcast:item:guid:<X>"]
            ["i", first, second, ..]
                if first.starts_with("podcast:guid:")
                    && second.starts_with("podcast:item:guid:") =>
            {
                let feed_guid = first
                    .strip_prefix("podcast:guid:")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let item_guid = second
                    .strip_prefix("podcast:item:guid:")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !feed_guid.is_empty() && !item_guid.is_empty() {
                    let entry = Pc20FavoriteItem::Item {
                        medium: active_medium,
                        feed_guid: Some(feed_guid),
                        item_guid,
                    };
                    if seen.insert(entry.identity_key()) {
                        doc.items.push(entry);
                    }
                }
            }
            // Publisher favorite: ["i", "podcast:publisher:guid:<P>"]
            ["i", value, ..] if value.starts_with("podcast:publisher:guid:") => {
                let publisher_guid = value
                    .strip_prefix("podcast:publisher:guid:")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !publisher_guid.is_empty() {
                    let entry = Pc20FavoriteItem::Publisher { publisher_guid };
                    if seen.insert(entry.identity_key()) {
                        doc.items.push(entry);
                    }
                }
            }
            // Feed favorite: ["i", "podcast:guid:<F>"]
            ["i", value, ..] if value.starts_with("podcast:guid:") => {
                let feed_guid = value
                    .strip_prefix("podcast:guid:")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !feed_guid.is_empty() {
                    let entry = Pc20FavoriteItem::Feed {
                        medium: active_medium,
                        feed_guid,
                    };
                    if seen.insert(entry.identity_key()) {
                        doc.items.push(entry);
                    }
                }
            }
            // Legacy 2-element item favorite: ["i", "podcast:item:guid:<X>"]
            ["i", value, ..] if value.starts_with("podcast:item:guid:") => {
                let item_guid = value
                    .strip_prefix("podcast:item:guid:")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !item_guid.is_empty() {
                    let entry = Pc20FavoriteItem::Item {
                        medium: active_medium,
                        feed_guid: None,
                        item_guid,
                    };
                    if seen.insert(entry.identity_key()) {
                        doc.items.push(entry);
                    }
                }
            }
            // Skip auto-emitted alt tags on round-trip so they don't accumulate.
            ["alt", _] => {}
            _ => {
                if !tag.is_empty() {
                    doc.unknown_tags.push(tag.clone());
                }
            }
        }
    }

    doc
}

/// Serialize the item payload tags in canonical `medium` runs (`podcast`,
/// `music`, `musicL`), followed by publisher tags and preserved unknown tags.
///
/// For `Pc20Visibility::Private`, the caller encrypts this tag list into
/// `event.content` via NIP-44 and puts only outer metadata tags
/// (`["visibility", "private"]`, `["alt", ...]`) on the public event.
pub fn serialize_payload_tags(doc: &Pc20FavoritesDoc) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for medium in [
        Pc20Medium::Podcast,
        Pc20Medium::Music,
        Pc20Medium::MusicPlaylist,
    ] {
        let mut run_tags: Vec<Vec<String>> = Vec::new();
        for item in &doc.items {
            if item.medium() != Some(medium) {
                continue;
            }
            if !seen.insert(item.identity_key()) {
                continue;
            }
            match item {
                Pc20FavoriteItem::Feed { feed_guid, .. } => {
                    run_tags.push(vec!["i".into(), format!("podcast:guid:{feed_guid}")]);
                }
                Pc20FavoriteItem::Item {
                    feed_guid: Some(fg),
                    item_guid,
                    ..
                } => {
                    run_tags.push(vec![
                        "i".into(),
                        format!("podcast:guid:{fg}"),
                        format!("podcast:item:guid:{item_guid}"),
                    ]);
                }
                Pc20FavoriteItem::Item {
                    feed_guid: None,
                    item_guid,
                    ..
                } => {
                    run_tags.push(vec!["i".into(), format!("podcast:item:guid:{item_guid}")]);
                }
                Pc20FavoriteItem::Publisher { .. } => {}
            }
        }
        if !run_tags.is_empty() {
            out.push(vec!["medium".into(), medium.as_wire_str().into()]);
            out.extend(run_tags);
        }
    }

    for item in &doc.items {
        if let Pc20FavoriteItem::Publisher { publisher_guid } = item
            && seen.insert(item.identity_key())
        {
            out.push(vec![
                "i".into(),
                format!("podcast:publisher:guid:{publisher_guid}"),
            ]);
        }
    }

    for tag in &doc.unknown_tags {
        out.push(tag.clone());
    }

    out
}

/// Serialize full public event tags for `Pc20Visibility::Public`, or outer
/// envelope tags for `Pc20Visibility::Private`.
pub fn serialize_outer_tags(doc: &Pc20FavoritesDoc) -> Vec<Vec<String>> {
    let mut tags = Vec::new();
    match doc.visibility {
        Pc20Visibility::Public => {
            tags.push(vec!["visibility".into(), "public".into()]);
            tags.extend(serialize_payload_tags(doc));
        }
        Pc20Visibility::Private => {
            tags.push(vec!["visibility".into(), "private".into()]);
        }
    }
    tags.push(vec![
        "alt".into(),
        "Podcasting 2.0 favorites and follows".into(),
    ]);
    tags
}

// ---------------------------------------------------------------------------
// 5 Anti-Data-Loss Safety Guards (Pure & Unit-Tested)
// ---------------------------------------------------------------------------

/// Guard 1: Per-account local signed-event floor persisted on device so stale
/// relays or empty responses can never downgrade a known newer event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEventFloor {
    pub created_at: u64,
    pub item_count: usize,
    pub event_id: Option<String>,
}

impl LocalEventFloor {
    /// Returns `true` if a fetched relay snapshot is strictly older than our
    /// known local signed floor and must be rejected.
    pub fn is_stale(&self, fetched_created_at: u64) -> bool {
        self.created_at > 0 && fetched_created_at < self.created_at
    }

    /// Returns `true` if an empty relay result contradicts a known non-empty
    /// local floor (which indicates relay gap/timeout, NOT zero favorites).
    pub fn rejects_empty_relay_result(&self) -> bool {
        self.created_at > 0 && self.item_count > 0
    }
}

/// Guard 2: Shrink guard error returned when a write would drop >50% of a
/// list that previously had ≥3 items without explicit clear confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShrinkGuardError {
    pub previous_count: usize,
    pub next_count: usize,
}

impl std::fmt::Display for ShrinkGuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Refusing to publish suspicious favorites shrink ({} -> {} items; >50% drop). Retry after syncing relays.",
            self.previous_count, self.next_count
        )
    }
}

pub fn check_shrink_guard(
    previous_count: usize,
    next_count: usize,
    explicit_clear: bool,
) -> Result<(), ShrinkGuardError> {
    if explicit_clear {
        return Ok(());
    }
    if previous_count >= 3 && next_count.saturating_mul(2) < previous_count {
        return Err(ShrinkGuardError {
            previous_count,
            next_count,
        });
    }
    Ok(())
}

/// Guard 3: Pre-sign drop assertion — guarantees every item present in `before`
/// is still present in `after` unless explicitly listed in `intentionally_removed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropAssertionError {
    pub unintended_drops: Vec<String>,
}

impl std::fmt::Display for DropAssertionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Refusing to sign kind 10333 update: {} unintended item drop(s) detected.",
            self.unintended_drops.len()
        )
    }
}

pub fn assert_no_unintended_drop(
    before: &[Pc20FavoriteItem],
    after: &[Pc20FavoriteItem],
    intentionally_removed: &[Pc20FavoriteItem],
) -> Result<(), DropAssertionError> {
    let after_keys: HashSet<String> = after.iter().map(Pc20FavoriteItem::identity_key).collect();
    let removed_keys: HashSet<String> = intentionally_removed
        .iter()
        .map(Pc20FavoriteItem::identity_key)
        .collect();
    let mut unintended = Vec::new();
    for item in before {
        let key = item.identity_key();
        if after_keys.contains(&key) || removed_keys.contains(&key) {
            continue;
        }
        // Legacy 2-element item upgraded to canonical 3-element item is NOT a drop.
        if let Pc20FavoriteItem::Item {
            medium,
            feed_guid: None,
            item_guid,
        } = item
        {
            let upgraded = after.iter().any(|a| {
                matches!(
                    a,
                    Pc20FavoriteItem::Item {
                        medium: am,
                        feed_guid: Some(_),
                        item_guid: ag,
                    } if am == medium && ag == item_guid
                )
            });
            let removed_by_guid = intentionally_removed.iter().any(|r| {
                matches!(
                    r,
                    Pc20FavoriteItem::Item {
                        medium: rm,
                        item_guid: rg,
                        ..
                    } if rm == medium && rg == item_guid
                )
            });
            if upgraded || removed_by_guid {
                continue;
            }
        }
        unintended.push(key);
    }
    if unintended.is_empty() {
        Ok(())
    } else {
        Err(DropAssertionError {
            unintended_drops: unintended,
        })
    }
}

/// Guard 4: Quorum read evaluation across responding relays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuorumDecision {
    /// Accepted newest event index into the fetched events slice.
    AcceptedNewest(usize),
    /// Confirmed empty list (quorum met and no local non-empty floor contradicted).
    ConfirmedEmpty,
    /// Must retry along `QUORUM_RETRY_DELAYS_SECS` before mutating.
    NeedsRetry(String),
}

/// Evaluate whether a batch of `(created_at, item_count)` relay snapshots meets
/// read quorum against an optional local floor.
pub fn evaluate_quorum(
    connected_read_relays: usize,
    fetched_events: &[(u64, usize)],
    floor: Option<&LocalEventFloor>,
) -> QuorumDecision {
    if fetched_events.is_empty() {
        if let Some(f) = floor
            && f.rejects_empty_relay_result()
        {
            return QuorumDecision::NeedsRetry(
                "Relays returned no kind 10333 event despite non-empty local floor".into(),
            );
        }
        if connected_read_relays < 2 {
            return QuorumDecision::NeedsRetry(format!(
                "Empty kind 10333 response with only {connected_read_relays} connected read relay(s)"
            ));
        }
        return QuorumDecision::ConfirmedEmpty;
    }

    let (best_idx, (best_ts, _)) = fetched_events
        .iter()
        .enumerate()
        .max_by_key(|(_, (ts, count))| (*ts, *count))
        .expect("non-empty checked above");

    if let Some(f) = floor
        && f.is_stale(*best_ts)
    {
        return QuorumDecision::NeedsRetry(format!(
            "Newest relay kind 10333 ({best_ts}) is older than local floor ({})",
            f.created_at
        ));
    }

    QuorumDecision::AcceptedNewest(best_idx)
}

/// Guard 5: Strictly monotonic `created_at` timestamp so replaceable updates
/// never lose tie-breaks on relays even under clock skew or rapid consecutive toggles.
pub fn next_monotonic_timestamp(
    now_secs: u64,
    floor_created_at: Option<u64>,
    base_created_at: Option<u64>,
) -> u64 {
    let max_seen = floor_created_at.unwrap_or(0).max(base_created_at.unwrap_or(0));
    if max_seen == 0 {
        now_secs
    } else {
        now_secs.max(max_seen.saturating_add(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_canonical_medium_runs_and_preserves_unknown_tags() {
        let input = vec![
            vec!["visibility".into(), "public".into()],
            vec!["medium".into(), "podcast".into()],
            vec!["i".into(), "podcast:guid:show-1".into()],
            vec![
                "i".into(),
                "podcast:guid:show-1".into(),
                "podcast:item:guid:ep-42".into(),
            ],
            vec!["medium".into(), "music".into()],
            vec!["i".into(), "podcast:guid:album-7".into()],
            vec!["medium".into(), "musicL".into()],
            vec!["i".into(), "podcast:guid:pl-9".into()],
            vec!["i".into(), "podcast:publisher:guid:pub-abc".into()],
            vec!["client".into(), "external-tag".into()],
        ];
        let doc = parse_tags(&input);
        assert_eq!(doc.visibility, Pc20Visibility::Public);
        assert_eq!(doc.items.len(), 5);
        assert_eq!(doc.unknown_tags, vec![vec!["client", "external-tag"]]);
        assert!(doc.contains_feed(Pc20Medium::Podcast, "SHOW-1"));
        assert!(doc.contains_feed(Pc20Medium::Music, "album-7"));
        assert!(doc.contains_feed(Pc20Medium::MusicPlaylist, "pl-9"));
        assert!(doc.contains_publisher("pub-abc"));

        let out = serialize_payload_tags(&doc);
        assert_eq!(
            out,
            vec![
                vec!["medium", "podcast"],
                vec!["i", "podcast:guid:show-1"],
                vec!["i", "podcast:guid:show-1", "podcast:item:guid:ep-42"],
                vec!["medium", "music"],
                vec!["i", "podcast:guid:album-7"],
                vec!["medium", "musicL"],
                vec!["i", "podcast:guid:pl-9"],
                vec!["i", "podcast:publisher:guid:pub-abc"],
                vec!["client", "external-tag"],
            ]
        );
    }

    #[test]
    fn legacy_two_element_item_upgrades_cleanly_without_drop_error() {
        let legacy = vec![
            vec!["medium".into(), "podcast".into()],
            vec!["i".into(), "podcast:item:guid:ep-99".into()],
        ];
        let before = parse_tags(&legacy);
        let mut after = before.clone();
        after.insert(Pc20FavoriteItem::Item {
            medium: Pc20Medium::Podcast,
            feed_guid: Some("feed-1".into()),
            item_guid: "ep-99".into(),
        });
        assert_eq!(after.items.len(), 1);
        assert!(assert_no_unintended_drop(&before.items, &after.items, &[]).is_ok());
    }

    #[test]
    fn guard_2_shrink_guard_blocks_suspicious_drop_but_allows_explicit_clear() {
        assert!(check_shrink_guard(2, 0, false).is_ok());
        assert!(check_shrink_guard(10, 5, false).is_ok());
        assert!(check_shrink_guard(10, 4, false).is_err());
        assert!(check_shrink_guard(3, 1, false).is_err());
        assert!(check_shrink_guard(10, 0, true).is_ok());
    }

    #[test]
    fn guard_3_pre_sign_drop_assertion_catches_silent_removals() {
        let a = Pc20FavoriteItem::Feed {
            medium: Pc20Medium::Podcast,
            feed_guid: "a".into(),
        };
        let b = Pc20FavoriteItem::Feed {
            medium: Pc20Medium::Podcast,
            feed_guid: "b".into(),
        };
        let err = assert_no_unintended_drop(&[a.clone(), b.clone()], std::slice::from_ref(&a), &[])
            .unwrap_err();
        assert_eq!(err.unintended_drops.len(), 1);
        assert!(assert_no_unintended_drop(&[a.clone(), b.clone()], &[a], &[b]).is_ok());
    }

    #[test]
    fn guard_1_and_4_quorum_and_floor_protect_against_stale_or_empty_relays() {
        let floor = LocalEventFloor {
            created_at: 200,
            item_count: 5,
            event_id: Some("ev1".into()),
        };
        assert!(matches!(
            evaluate_quorum(3, &[], Some(&floor)),
            QuorumDecision::NeedsRetry(_)
        ));
        assert!(matches!(
            evaluate_quorum(3, &[(150, 4)], Some(&floor)),
            QuorumDecision::NeedsRetry(_)
        ));
        assert_eq!(
            evaluate_quorum(1, &[(200, 5), (250, 6)], Some(&floor)),
            QuorumDecision::AcceptedNewest(1)
        );
        assert!(matches!(
            evaluate_quorum(1, &[], None),
            QuorumDecision::NeedsRetry(_)
        ));
        assert_eq!(evaluate_quorum(2, &[], None), QuorumDecision::ConfirmedEmpty);
    }

    #[test]
    fn guard_5_monotonic_timestamp_always_advances() {
        assert_eq!(next_monotonic_timestamp(100, None, None), 100);
        assert_eq!(next_monotonic_timestamp(100, Some(100), None), 101);
        assert_eq!(next_monotonic_timestamp(90, Some(120), Some(115)), 121);
        assert_eq!(next_monotonic_timestamp(200, Some(120), Some(150)), 200);
    }
}
