//! Atomic NIP-09 Commerce Deletion (`kind 5`) builders and deterministic
//! same-author tombstone resolution.
//!
//! Explicitly emits `["k", kind]` tags alongside `["e", id]` and `["a", coord]`
//! because `nostr::nips::nip09::EventDeletionRequest` omits `k` tags, ensuring
//! relays and `#k` deletion queries index commerce tombstones reliably.

use crate::event::tag_values;
use nostr::event::{Event, Tag};
use std::collections::{BTreeSet, HashMap, HashSet};

use super::normalize_coordinate;

/// A single commerce event or addressable coordinate targeted for NIP-09 deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommerceDeletionTarget {
    pub event_id: Option<String>,
    pub coordinate: Option<String>,
    pub kind: u16,
}

/// Build deduplicated NIP-09 deletion tags (`e`, `a`, and explicit `k`) for one
/// or more commerce targets (e.g. a product family parent + all child variations).
pub fn build_commerce_deletion_tags(targets: &[CommerceDeletionTarget]) -> Vec<Tag> {
    let mut event_ids: BTreeSet<String> = BTreeSet::new();
    let mut coordinates: BTreeSet<String> = BTreeSet::new();
    let mut kinds: BTreeSet<u16> = BTreeSet::new();

    for target in targets {
        kinds.insert(target.kind);
        if let Some(id) = target.event_id.as_deref().map(str::trim) {
            let lower = id.to_ascii_lowercase();
            if lower.len() == 64 && lower.chars().all(|c| c.is_ascii_hexdigit()) {
                event_ids.insert(lower);
            }
        }
        if let Some(coord) = target.coordinate.as_deref()
            && let Some(norm) = normalize_coordinate(coord)
        {
            coordinates.insert(norm);
        }
    }

    let mut tags = Vec::with_capacity(event_ids.len() + coordinates.len() + kinds.len());
    for id in event_ids {
        tags.push(Tag::custom("e", vec![id]));
    }
    for coord in coordinates {
        tags.push(Tag::custom("a", vec![coord]));
    }
    for kind in kinds {
        tags.push(Tag::custom("k", vec![kind.to_string()]));
    }
    tags
}

/// Parsed NIP-09 (`kind 5`) deletion evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletionEvidence {
    pub deletion_event_id: String,
    pub author_pubkey: String,
    pub deleted_at: u64,
    pub targeted_event_ids: Vec<String>,
    pub targeted_coordinates: Vec<String>,
    pub targeted_kinds: Vec<u16>,
}

/// Parse a verified `kind 5` event into [`DeletionEvidence`].
pub fn parse_commerce_deletion(event: &Event) -> Option<DeletionEvidence> {
    if event.kind.as_u16() != 5 {
        return None;
    }
    let author_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    let deletion_event_id = event.id.to_hex().to_ascii_lowercase();
    let deleted_at = event.created_at.as_secs();

    let targeted_event_ids: Vec<String> = tag_values(event, "e")
        .into_iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .collect();

    let targeted_coordinates: Vec<String> = tag_values(event, "a")
        .into_iter()
        .filter_map(|s| normalize_coordinate(&s))
        .collect();

    let targeted_kinds: Vec<u16> = tag_values(event, "k")
        .into_iter()
        .filter_map(|s| s.trim().parse::<u16>().ok())
        .collect();

    if targeted_event_ids.is_empty() && targeted_coordinates.is_empty() {
        return None;
    }

    Some(DeletionEvidence {
        deletion_event_id,
        author_pubkey,
        deleted_at,
        targeted_event_ids,
        targeted_coordinates,
        targeted_kinds,
    })
}

/// Candidate commerce event evaluated against a [`ProductDeletionIndex`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletionCandidate {
    pub event_id: String,
    pub author_pubkey: String,
    pub coordinate: Option<String>,
    pub created_at: u64,
}

/// Result of resolving a candidate event against verified same-author deletions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeletionResolution {
    pub deleted: bool,
    pub matched_by_event_id: bool,
    pub deletion_event_id: Option<String>,
    pub deleted_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TombstoneEntry {
    deleted_at: u64,
    deletion_event_id: String,
}

fn is_newer_tombstone(candidate: &TombstoneEntry, existing: &TombstoneEntry) -> bool {
    (
        candidate.deleted_at,
        std::cmp::Reverse(&candidate.deletion_event_id),
    ) > (
        existing.deleted_at,
        std::cmp::Reverse(&existing.deletion_event_id),
    )
}

/// Deterministic same-author NIP-09 tombstone index.
///
/// Precedence:
/// 1. Same-author exact `e`-tag match -> deleted unconditionally.
/// 2. Same-author normalized `a`-tag match -> deleted iff `deleted_at >= candidate.created_at`.
/// 3. Multiple matching deletions tie-break by highest `deleted_at`, then
///    lexicographically lowest `deletion_event_id`.
#[derive(Clone, Debug, Default)]
pub struct ProductDeletionIndex {
    by_event_id: HashMap<(String, String), TombstoneEntry>,
    by_coordinate: HashMap<(String, String), TombstoneEntry>,
}

impl ProductDeletionIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_events(events: &[Event]) -> Self {
        let mut index = Self::new();
        for event in events {
            if let Some(evidence) = parse_commerce_deletion(event) {
                index.insert_evidence(evidence);
            }
        }
        index
    }

    pub fn insert_evidence(&mut self, evidence: DeletionEvidence) {
        let author = evidence.author_pubkey.trim().to_ascii_lowercase();
        let entry = TombstoneEntry {
            deleted_at: evidence.deleted_at,
            deletion_event_id: evidence.deletion_event_id.trim().to_ascii_lowercase(),
        };

        for eid in evidence.targeted_event_ids {
            let key = (author.clone(), eid.trim().to_ascii_lowercase());
            self.by_event_id
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_tombstone(&entry, prev) {
                        *prev = entry.clone();
                    }
                })
                .or_insert_with(|| entry.clone());
        }

        for coord in evidence.targeted_coordinates {
            if let Some(norm) = normalize_coordinate(&coord) {
                let key = (author.clone(), norm);
                self.by_coordinate
                    .entry(key)
                    .and_modify(|prev| {
                        if is_newer_tombstone(&entry, prev) {
                            *prev = entry.clone();
                        }
                    })
                    .or_insert_with(|| entry.clone());
            }
        }
    }

    pub fn resolve(&self, candidate: &DeletionCandidate) -> DeletionResolution {
        let author = candidate.author_pubkey.trim().to_ascii_lowercase();
        let eid = candidate.event_id.trim().to_ascii_lowercase();

        if let Some(entry) = self.by_event_id.get(&(author.clone(), eid)) {
            return DeletionResolution {
                deleted: true,
                matched_by_event_id: true,
                deletion_event_id: Some(entry.deletion_event_id.clone()),
                deleted_at: Some(entry.deleted_at),
            };
        }

        if let Some(coord) = candidate
            .coordinate
            .as_deref()
            .and_then(normalize_coordinate)
            && let Some(entry) = self.by_coordinate.get(&(author, coord))
            && entry.deleted_at >= candidate.created_at
        {
            return DeletionResolution {
                deleted: true,
                matched_by_event_id: false,
                deletion_event_id: Some(entry.deletion_event_id.clone()),
                deleted_at: Some(entry.deleted_at),
            };
        }

        DeletionResolution::default()
    }

    pub fn is_deleted(&self, candidate: &DeletionCandidate) -> bool {
        self.resolve(candidate).deleted
    }
}

/// Collect ALL verified same-author NIP-09 `kind 5` deletion event IDs targeting
/// each `e`-tag event ID (optionally filtered to `k == expected_kind` when the
/// deletion carries `k` tags).
///
/// Used by Event Markets v2 `kind 3841` DAG reduction so a `repair` transition
/// must cite the actual same-author `deletion_event_id` that deleted its target.
pub fn collect_event_deletion_ids_by_target(
    events: &[Event],
    author_pubkey: &str,
    expected_kind: Option<u16>,
) -> HashMap<String, HashSet<String>> {
    let author_norm = author_pubkey.trim().to_ascii_lowercase();
    let mut by_target: HashMap<String, HashSet<String>> = HashMap::new();
    for event in events {
        if event.kind.as_u16() != 5 || event.verify().is_err() {
            continue;
        }
        let Some(evidence) = parse_commerce_deletion(event) else {
            continue;
        };
        if evidence.author_pubkey != author_norm {
            continue;
        }
        if let Some(k) = expected_kind
            && !evidence.targeted_kinds.is_empty()
            && !evidence.targeted_kinds.contains(&k)
        {
            continue;
        }
        for target_id in evidence.targeted_event_ids {
            by_target
                .entry(target_id)
                .or_default()
                .insert(evidence.deletion_event_id.clone());
        }
    }
    by_target
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nips::nip99_commerce::{KIND_COLLECTION, KIND_PRODUCT};
    use nostr::event::FinalizeEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind, Timestamp};

    #[test]
    fn test_build_atomic_family_deletion_emits_e_a_and_k() {
        let pk = "a".repeat(64);
        let id_parent = "1".repeat(64);
        let id_child = "2".repeat(64);
        let tags = build_commerce_deletion_tags(&[
            CommerceDeletionTarget {
                event_id: Some(id_parent.clone()),
                coordinate: Some(format!("30402:{pk}:shirt")),
                kind: KIND_PRODUCT,
            },
            CommerceDeletionTarget {
                event_id: Some(id_child.clone()),
                coordinate: Some(format!("30402:{pk}:shirt-s")),
                kind: KIND_PRODUCT,
            },
        ]);

        let e_tags: Vec<&str> = tags
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content())
            .collect();
        let a_tags: Vec<&str> = tags
            .iter()
            .filter(|t| t.kind() == "a")
            .filter_map(|t| t.content())
            .collect();
        let k_tags: Vec<&str> = tags
            .iter()
            .filter(|t| t.kind() == "k")
            .filter_map(|t| t.content())
            .collect();

        assert_eq!(e_tags, vec![id_parent.as_str(), id_child.as_str()]);
        assert_eq!(
            a_tags,
            vec![format!("30402:{pk}:shirt"), format!("30402:{pk}:shirt-s")]
        );
        assert_eq!(k_tags, vec!["30402"]);
    }

    #[test]
    fn test_deletion_precedence_and_same_author_guard() {
        let author = Keys::generate();
        let attacker = Keys::generate();
        let author_hex = author.public_key().to_hex();
        let coord = format!("30402:{author_hex}:lamp");
        let old_id = "3".repeat(64);
        let new_id = "4".repeat(64);

        // Attacker tries to delete author's event -> ignored
        let spoof_tags = build_commerce_deletion_tags(&[CommerceDeletionTarget {
            event_id: Some(old_id.clone()),
            coordinate: Some(coord.clone()),
            kind: KIND_PRODUCT,
        }]);
        let spoof_ev = EventBuilder::new(Kind::EventDeletion, "")
            .tags(spoof_tags)
            .custom_created_at(Timestamp::from(2000))
            .finalize(&attacker)
            .unwrap();

        // Author deletes by coordinate at t=1500
        let coord_del_tags = build_commerce_deletion_tags(&[CommerceDeletionTarget {
            event_id: None,
            coordinate: Some(coord.clone()),
            kind: KIND_PRODUCT,
        }]);
        let coord_del_ev = EventBuilder::new(Kind::EventDeletion, "")
            .tags(coord_del_tags)
            .custom_created_at(Timestamp::from(1500))
            .finalize(&author)
            .unwrap();

        let index = ProductDeletionIndex::from_events(&[spoof_ev, coord_del_ev]);

        // Revision created at t=1500 (equal boundary) is deleted
        assert!(index.is_deleted(&DeletionCandidate {
            event_id: old_id.clone(),
            author_pubkey: author_hex.clone(),
            coordinate: Some(coord.clone()),
            created_at: 1500,
        }));

        // Republished newer revision at t=1600 survives a-tag deletion
        assert!(!index.is_deleted(&DeletionCandidate {
            event_id: new_id.clone(),
            author_pubkey: author_hex.clone(),
            coordinate: Some(coord.clone()),
            created_at: 1600,
        }));

        // Unconditional e-tag deletion deletes even if created_at > deleted_at
        let mut idx2 = ProductDeletionIndex::new();
        idx2.insert_evidence(DeletionEvidence {
            deletion_event_id: "0".repeat(64),
            author_pubkey: author_hex.clone(),
            deleted_at: 1000,
            targeted_event_ids: vec![new_id.clone()],
            targeted_coordinates: vec![],
            targeted_kinds: vec![KIND_COLLECTION],
        });
        let res = idx2.resolve(&DeletionCandidate {
            event_id: new_id,
            author_pubkey: author_hex,
            coordinate: Some(coord),
            created_at: 9999,
        });
        assert!(res.deleted);
        assert!(res.matched_by_event_id);
    }

    #[test]
    fn test_deletion_tie_break_prefers_lowest_event_id() {
        let author = "b".repeat(64);
        let coord = format!("30402:{author}:mug");
        let mut idx = ProductDeletionIndex::new();
        idx.insert_evidence(DeletionEvidence {
            deletion_event_id: "f".repeat(64),
            author_pubkey: author.clone(),
            deleted_at: 5000,
            targeted_event_ids: vec![],
            targeted_coordinates: vec![coord.clone()],
            targeted_kinds: vec![KIND_PRODUCT],
        });
        idx.insert_evidence(DeletionEvidence {
            deletion_event_id: "1".repeat(64),
            author_pubkey: author.clone(),
            deleted_at: 5000,
            targeted_event_ids: vec![],
            targeted_coordinates: vec![coord.clone()],
            targeted_kinds: vec![KIND_PRODUCT],
        });
        let res = idx.resolve(&DeletionCandidate {
            event_id: "a".repeat(64),
            author_pubkey: author,
            coordinate: Some(coord),
            created_at: 4000,
        });
        assert!(res.deleted);
        assert_eq!(res.deletion_event_id.as_deref(), Some("1".repeat(64).as_str()));
    }

    #[test]
    fn test_collect_event_deletion_ids_by_target_filters_author_and_kind() {
        let organizer = Keys::generate();
        let attacker = Keys::generate();
        let org_hex = organizer.public_key().to_hex();
        let target_id = "7".repeat(64);

        let valid_del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(build_commerce_deletion_tags(&[CommerceDeletionTarget {
                event_id: Some(target_id.clone()),
                coordinate: None,
                kind: 3841,
            }]))
            .finalize(&organizer)
            .unwrap();
        let attacker_del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(build_commerce_deletion_tags(&[CommerceDeletionTarget {
                event_id: Some(target_id.clone()),
                coordinate: None,
                kind: 3841,
            }]))
            .finalize(&attacker)
            .unwrap();
        let wrong_kind_del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(build_commerce_deletion_tags(&[CommerceDeletionTarget {
                event_id: Some(target_id.clone()),
                coordinate: None,
                kind: KIND_PRODUCT,
            }]))
            .finalize(&organizer)
            .unwrap();

        let map = collect_event_deletion_ids_by_target(
            &[valid_del.clone(), attacker_del, wrong_kind_del],
            &org_hex,
            Some(3841),
        );
        let ids = map.get(&target_id).expect("target should be recorded");
        assert_eq!(ids.len(), 1);
        assert!(ids.contains(&valid_del.id.to_hex()));
    }
}
