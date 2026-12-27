//! Mainstream Generic Entity Ratings (`kind 34259`)
//!
//! Community-interoperable star ratings & reviews for recipes, places, products, books,
//! profiles, events, and relays. Uses a deterministic Star Resolution Truth Table so
//! both `s` (`1.0..=5.0`) and normalized `rating` (`0.0..=1.0`) tags aggregate cleanly.
use crate::sort::CompactSortExt;
use nostr::event::Event;
use std::collections::HashMap;

pub const KIND_ENTITY_RATING: u16 = 34259;

/// Standard rating mark (`m` tag) domains.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RatingMark {
    Books,
    Recipes,
    Places,
    Products,
    Games,
    Event,
    Profile,
    Relay,
    Custom(String),
}

impl RatingMark {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Books => "books",
            Self::Recipes => "recipes",
            Self::Places => "places",
            Self::Products => "products",
            Self::Games => "games",
            Self::Event => "event",
            Self::Profile => "profile",
            Self::Relay => "relay",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "books" | "book" => Self::Books,
            "recipes" | "recipe" => Self::Recipes,
            "places" | "place" => Self::Places,
            "products" | "product" => Self::Products,
            "games" | "game" => Self::Games,
            "event" | "note" => Self::Event,
            "profile" | "user" => Self::Profile,
            "relay" => Self::Relay,
            other => Self::Custom(other.to_string()),
        }
    }
}

/// Parsed `kind 34259` entity rating record.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityRatingRecord {
    pub event_id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub d_tag: String,
    pub mark: RatingMark,
    /// Canonical target identifier (with any leading `<mark>:` stripped).
    pub target_key: String,
    /// Resolved 1.0–5.0 star rating (`None` for comment-only reviews without a valid score).
    pub stars: Option<f64>,
    pub content: String,
    pub has_comment: bool,
}

/// Aggregated star rating statistics across unique reviewers.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RatingAggregate {
    pub total_reviews: usize,
    pub star_count: usize,
    pub average_stars: Option<f64>,
    /// Histogram for 1★..=5★ buckets (index 0 = 1 star, index 4 = 5 stars).
    pub histogram: [usize; 5],
}

/// Canonical `d` tag for publishing a `kind 34259` rating (`"<mark>:<target>"`).
pub fn canonical_rating_d_tag(mark: &RatingMark, target: &str) -> String {
    let prefix = format!("{}:", mark.as_str());
    let clean = target.trim().strip_prefix(&prefix).unwrap_or(target.trim());
    format!("{}:{clean}", mark.as_str())
}

/// All `#d` values to query for cross-client interop: BOTH `"<mark>:<target>"` AND bare `"<target>"`.
pub fn query_d_tags_for_target(mark: &RatingMark, target: &str) -> Vec<String> {
    let prefix = format!("{}:", mark.as_str());
    let bare = target
        .trim()
        .strip_prefix(&prefix)
        .unwrap_or(target.trim())
        .to_string();
    let prefixed = format!("{}:{bare}", mark.as_str());
    if bare.is_empty() {
        Vec::new()
    } else if prefixed == bare {
        vec![bare]
    } else {
        vec![prefixed, bare]
    }
}

/// Deterministic Star Resolution Truth Table:
/// 1. `s` tag in `1.0..=5.0` -> authoritative `Some(s)`.
/// 2. Else `rating` in `0.0..=1.0` inclusive -> `Some(rating * 5.0)`.
/// 3. Else `rating` in `1.0 < x <= 5.0` -> `Some(x)`.
/// 4. Else -> `None`.
pub fn resolve_stars(s_tag: Option<&str>, rating_tag: Option<&str>) -> Option<f64> {
    if let Some(s) = s_tag.and_then(|v| v.trim().parse::<f64>().ok())
        && s.is_finite()
        && (1.0..=5.0).contains(&s)
    {
        return Some(s);
    }
    if let Some(r) = rating_tag.and_then(|v| v.trim().parse::<f64>().ok())
        && r.is_finite()
    {
        if (0.0..=1.0).contains(&r) {
            return Some((r * 5.0).clamp(0.0, 5.0));
        }
        if r > 1.0 && r <= 5.0 {
            return Some(r);
        }
    }
    None
}

/// Format normalized `0.000..=1.000` rating tag value from a 1.0–5.0 star rating.
pub fn format_normalized_rating(stars: f64) -> String {
    format!("{:.3}", (stars.clamp(0.0, 5.0) / 5.0))
}

/// Format `s` star tag value (`"4.5"` or `"5"`).
pub fn format_star_tag(stars: f64) -> String {
    let clamped = (stars.clamp(1.0, 5.0) * 2.0).round() / 2.0;
    if (clamped.fract()).abs() < f64::EPSILON {
        format!("{:.0}", clamped)
    } else {
        format!("{:.1}", clamped)
    }
}

/// Parse a `kind 34259` event into an [`EntityRatingRecord`].
pub fn parse_entity_rating(event: &Event) -> Option<EntityRatingRecord> {
    if event.kind.as_u16() != KIND_ENTITY_RATING {
        return None;
    }
    let mut d_tag = String::new();
    let mut mark_raw = None;
    let mut s_raw = None;
    let mut rating_raw = None;
    let mut coord_ref = None;
    let mut event_ref = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            continue;
        };
        let val = slice.get(1).map(String::as_str).unwrap_or("");
        match name {
            "d" if d_tag.is_empty() => d_tag = val.trim().to_string(),
            "m" if mark_raw.is_none() && !val.trim().is_empty() => mark_raw = Some(val.trim()),
            "s" if s_raw.is_none() => s_raw = Some(val),
            "rating" if rating_raw.is_none() => rating_raw = Some(val),
            "a" | "A" if coord_ref.is_none() && !val.trim().is_empty() => {
                coord_ref = Some(val.trim().to_string());
            }
            "e" if event_ref.is_none() && !val.trim().is_empty() => {
                event_ref = Some(val.trim().to_string());
            }
            _ => {}
        }
    }

    if d_tag.is_empty() && coord_ref.is_none() && event_ref.is_none() {
        return None;
    }
    let mark = mark_raw
        .map(RatingMark::parse)
        .unwrap_or_else(|| {
            if let Some((prefix, _)) = d_tag.split_once(':') {
                RatingMark::parse(prefix)
            } else {
                RatingMark::Event
            }
        });
    let prefix = format!("{}:", mark.as_str());
    let target_key = if let Some(c) = coord_ref {
        c
    } else if let Some(e) = event_ref {
        e
    } else {
        d_tag.strip_prefix(&prefix).unwrap_or(&d_tag).to_string()
    };

    let stars = resolve_stars(s_raw, rating_raw);
    let content = event.content.trim().to_string();
    let has_comment = !content.is_empty();

    Some(EntityRatingRecord {
        event_id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        d_tag,
        mark,
        target_key,
        stars,
        content,
        has_comment,
    })
}

/// Deduplicate ratings for a single queried target strictly per `(author_pubkey, queried_target)`
/// keeping newest `(created_at, Reverse(event_id))`.
///
/// Prevents vote-stuffing via multiple arbitrary `d` tags targeting the same `a`/`e` entity.
pub fn deduplicate_ratings_for_target(
    records: Vec<EntityRatingRecord>,
    queried_target: &str,
) -> Vec<EntityRatingRecord> {
    let target_norm = queried_target.trim().to_ascii_lowercase();
    let mut by_author: HashMap<(String, String), EntityRatingRecord> = HashMap::new();
    for rec in records {
        let key = (rec.pubkey.to_ascii_lowercase(), target_norm.clone());
        by_author
            .entry(key)
            .and_modify(|cur| {
                if (rec.created_at, std::cmp::Reverse(&rec.event_id))
                    > (cur.created_at, std::cmp::Reverse(&cur.event_id))
                {
                    *cur = rec.clone();
                }
            })
            .or_insert(rec);
    }
    let mut out: Vec<EntityRatingRecord> = by_author.into_values().collect();
    out.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
    out
}

/// Deduplicate ratings per `(author_pubkey, target_key)` keeping newest `(created_at, Reverse(event_id))`.
pub fn deduplicate_ratings(records: Vec<EntityRatingRecord>) -> Vec<EntityRatingRecord> {
    let mut by_author: HashMap<(String, String), EntityRatingRecord> = HashMap::new();
    for rec in records {
        let key = (rec.pubkey.clone(), rec.target_key.clone());
        by_author
            .entry(key)
            .and_modify(|cur| {
                if (rec.created_at, std::cmp::Reverse(&rec.event_id))
                    > (cur.created_at, std::cmp::Reverse(&cur.event_id))
                {
                    *cur = rec.clone();
                }
            })
            .or_insert(rec);
    }
    let mut out: Vec<EntityRatingRecord> = by_author.into_values().collect();
    out.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
    out
}

/// Aggregate deduplicated entity ratings into average stars and 1★–5★ histogram.
pub fn aggregate_ratings(records: &[EntityRatingRecord]) -> RatingAggregate {
    let mut agg = RatingAggregate {
        total_reviews: records.len(),
        ..Default::default()
    };
    let mut sum = 0.0f64;
    for rec in records {
        if let Some(stars) = rec.stars {
            sum += stars;
            agg.star_count += 1;
            let bucket = (stars.round() as usize).clamp(1, 5) - 1;
            agg.histogram[bucket] += 1;
        }
    }
    if agg.star_count > 0 {
        agg.average_stars = Some(sum / agg.star_count as f64);
    }
    agg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_resolution_truth_table() {
        // 1. `s` tag is authoritative when in 1..=5
        assert_eq!(resolve_stars(Some("4.5"), Some("0.200")), Some(4.5));
        // 2. Normalized `rating` 0..=1 maps linearly to 0..=5 (including "1" -> 5.0)
        assert_eq!(resolve_stars(None, Some("1")), Some(5.0));
        assert_eq!(resolve_stars(None, Some("0.8")), Some(4.0));
        // 3. Raw 1 < rating <= 5 fallback
        assert_eq!(resolve_stars(None, Some("3.5")), Some(3.5));
        // 4. Out-of-range or garbage -> None
        assert_eq!(resolve_stars(Some("99"), Some("-1")), None);
        assert_eq!(resolve_stars(None, None), None);
    }

    #[test]
    fn queries_both_prefixed_and_bare_d_tags() {
        let tags = query_d_tags_for_target(&RatingMark::Recipes, "30023:abc:sourdough");
        assert_eq!(
            tags,
            vec![
                "recipes:30023:abc:sourdough".to_string(),
                "30023:abc:sourdough".to_string()
            ]
        );
    }

    #[test]
    fn deduplicates_per_author_and_aggregates() {
        let recs = deduplicate_ratings(vec![
            EntityRatingRecord {
                event_id: "1".into(),
                pubkey: "alice".into(),
                created_at: 100,
                d_tag: "recipes:x".into(),
                mark: RatingMark::Recipes,
                target_key: "x".into(),
                stars: Some(3.0),
                content: "old".into(),
                has_comment: true,
            },
            EntityRatingRecord {
                event_id: "2".into(),
                pubkey: "alice".into(),
                created_at: 200,
                d_tag: "recipes:x".into(),
                mark: RatingMark::Recipes,
                target_key: "x".into(),
                stars: Some(5.0),
                content: "updated".into(),
                has_comment: true,
            },
            EntityRatingRecord {
                event_id: "3".into(),
                pubkey: "bob".into(),
                created_at: 150,
                d_tag: "recipes:x".into(),
                mark: RatingMark::Recipes,
                target_key: "x".into(),
                stars: Some(4.0),
                content: "".into(),
                has_comment: false,
            },
        ]);
        assert_eq!(recs.len(), 2);
        let agg = aggregate_ratings(&recs);
        assert_eq!(agg.star_count, 2);
        assert_eq!(agg.average_stars, Some(4.5));
        assert_eq!(agg.histogram, [0, 0, 0, 1, 1]);
    }

    #[test]
    fn deduplicate_ratings_for_target_prevents_multi_d_tag_vote_stuffing() {
        let recs = deduplicate_ratings_for_target(
            vec![
                EntityRatingRecord {
                    event_id: "a1".into(),
                    pubkey: "alice".into(),
                    created_at: 100,
                    d_tag: "stuff-1".into(),
                    mark: RatingMark::Recipes,
                    target_key: "stuff-1".into(),
                    stars: Some(5.0),
                    content: "first".into(),
                    has_comment: true,
                },
                EntityRatingRecord {
                    event_id: "a2".into(),
                    pubkey: "ALICE".into(),
                    created_at: 200,
                    d_tag: "stuff-2".into(),
                    mark: RatingMark::Recipes,
                    target_key: "stuff-2".into(),
                    stars: Some(1.0),
                    content: "second".into(),
                    has_comment: true,
                },
            ],
            "30023:abc:sourdough",
        );
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].event_id, "a2");
        assert_eq!(recs[0].stars, Some(1.0));
    }
}
