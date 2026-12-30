//! Mostro reputation events (kind 38384).
//!
//! Phase 8: parse, cache, and surface counterparty reputation from
//! the daemon's kind 38384 rating events. The daemon publishes these
//! as NIP-33 parameterized replaceable events with `y=mostro z=rating`
//! platform tags.
//!
//! **Reputation keying**: per `mostro/src/nip33.rs` and
//! `mostro/docs/SEPARATE_EVENT_KINDS_SPEC.md`, the daemon keys kind 38384
//! parameterized replaceable rating events by `d` = the rated user's master
//! pubkey (for non-privacy-mode users). Queries by `#d = counterparty_pubkey`
//! on the daemon's own relays return the daemon's aggregated rating when
//! available, complementing inline `Payload::Peer.reputation` snapshots
//! (`record_peer_reputation`).
//!
//! See `mostro/src/nip33.rs:83-96` and `mostro-core/src/rating.rs`.

use dioxus::prelude::*;
use mostro_core::prelude::Rating;
use nostr::prelude::*;
use nostr::event::Event as NostrEvent;

/// Kind for Mostro rating events.
pub const RATING_EVENT_KIND: u16 = 38384;

/// Parse and authenticate a kind 38384 event into a `(pubkey_hex, Rating)` pair.
///
/// Validates:
/// - Kind is 38384.
/// - Event author matches the expected Mostro daemon (`daemon_pk`).
/// - Event ID and Schnorr signature verify (`event.verify().is_ok()`).
/// - Has `["z", "rating"]` tag (`["y", "mostro"]` is optional because upstream
///   `mostrod` omits the `y` tag on kind-38384 rating events — see
///   `mostro/src/app/rate_user.rs` and `mostro-core/src/rating.rs`).
/// - Has a non-empty `d` tag whose value is the rated user's hex pubkey.
/// - Tags parse successfully into `mostro_core::prelude::Rating`.
///
/// Returns `None` on any validation or signature failure.
pub fn parse_rating_event(event: &NostrEvent, daemon_pk: &PublicKey) -> Option<(String, Rating)> {
    if event.kind.as_u16() != RATING_EVENT_KIND {
        return None;
    }
    if event.pubkey != *daemon_pk {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }

    // Validate the rating marker tag (`["y", "mostro"]` is optional).
    let has_z = event.tags.iter().any(|t| {
        t.kind() == "z"
            && t.as_slice().get(1).map(|s| s.as_str()) == Some("rating")
    });
    if !has_z {
        return None;
    }

    // Extract the d-tag value (the pubkey the daemon indexed the rating
    // under — see the module doc for the keying caveat; keyed literally).
    let pubkey = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.as_slice().get(1).map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)?;

    // Parse rating from the event tags.
    let rating = Rating::from_tags(event.tags.clone()).ok()?;

    Some((pubkey, rating))
}

/// Record a reputation snapshot delivered inline in `Payload::Peer`.
///
/// The daemon attaches `Peer.reputation: Option<UserInfo>` when disclosing
/// the counterparty (`FiatSentOk`) or an assigned solver
/// (`AdminTookDispute`). The cache is keyed by the normalized hex pubkey
/// carried in the payload. Current mostrod sends `None`; this keeps the
/// client correct the day it populates the field.
pub fn record_peer_reputation(peer: &mostro_core::prelude::Peer) {
    let Some((hex, rating)) = peer_reputation_snapshot(peer) else {
        return;
    };
    // GlobalSignal writes require a Dioxus runtime; `apply_mostro_action`
    // unit tests exercise the FSM without one, so skip the cache write
    // there (the mapping itself is covered by its own test below).
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    upsert_rating(hex, rating);
}

/// Pure `Peer` → `(normalized hex pubkey, Rating)` mapping.
///
/// Returns `None` when the payload carries no reputation or the pubkey
/// can't be normalized. `UserInfo` carries only the aggregate
/// (rating/reviews/days); the min/max/last snapshot fields default to
/// the rounded aggregate.
fn peer_reputation_snapshot(peer: &mostro_core::prelude::Peer) -> Option<(String, Rating)> {
    let info = peer.reputation.as_ref()?;
    let hex = PublicKey::from_hex(&peer.pubkey)
        .or_else(|_| PublicKey::from_bech32(&peer.pubkey))
        .ok()
        .map(|pk| pk.to_hex())
        .or_else(|| {
            log::debug!(
                "peer reputation with unparseable pubkey: {}",
                peer.pubkey
            );
            None
        })?;
    let reviews = info.reviews.max(0) as u64;
    let rounded = if reviews == 0 || !info.rating.is_finite() || info.rating <= 0.0 {
        0
    } else {
        info.rating.round().clamp(1.0, 5.0) as u8
    };
    let mut rating = Rating::new(
        reviews,
        if reviews == 0 { 0.0 } else { info.rating },
        rounded,
        rounded,
        rounded,
    );
    rating.since = info.since;
    Some((hex, rating))
}

/// Build a subscription filter for a single user's rating event.
///
/// `author` is the daemon's pubkey; `user_pubkey_hex` is the rated user's
/// hex master pubkey (the d-tag value).
pub fn rating_filter(author: PublicKey, user_pubkey_hex: &str) -> nostr::filter::Filter {
    nostr::filter::Filter::new()
        .kind(nostr::event::Kind::Custom(RATING_EVENT_KIND))
        .author(author)
        .identifier(user_pubkey_hex.to_string())
        .limit(1)
}

/// Build a batch subscription filter for multiple users' ratings.
#[cfg(test)]
pub fn rating_filter_batch(
    author: PublicKey,
    user_pubkeys_hex: &[String],
) -> nostr::filter::Filter {
    nostr::filter::Filter::new()
        .kind(nostr::event::Kind::Custom(RATING_EVENT_KIND))
        .author(author)
        .identifiers(user_pubkeys_hex.to_vec())
        .limit(user_pubkeys_hex.len())
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

/// Maximum cached entries. Sized for typical usage (a few hundred
/// counterparties across all trades). Bug #4 fix: replaced the previous
/// HashMap-backed cache (which used `keys().next()` for eviction —
/// non-deterministic iteration order could evict a recently-used entry)
/// with a real `lru::LruCache` that tracks access order properly.
const MAX_CACHE: usize = 500;

/// Newtype around `mostro_core::Rating` adding `PartialEq` so `RATINGS`
/// can live in an O(1) per-pubkey [`GlobalEntityStore`].
#[derive(Clone, Debug)]
pub struct CachedRating(pub Rating);

impl PartialEq for CachedRating {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_reviews == other.0.total_reviews
            && self.0.total_rating.to_bits() == other.0.total_rating.to_bits()
            && self.0.last_rating == other.0.last_rating
            && self.0.max_rate == other.0.max_rate
            && self.0.min_rate == other.0.min_rate
            && self.0.since == other.0.since
    }
}

/// Global O(1) per-pubkey reactive cache: hex master pubkey → Rating.
pub static RATINGS: crate::stores::entity_store::GlobalEntityStore<String, CachedRating> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(MAX_CACHE));

/// O(1) per-pubkey reactive read for UI components.
pub fn get_rating_tracked(pubkey_hex: &str) -> Option<Rating> {
    use crate::stores::entity_store::EntityStoreExt;
    RATINGS.resolve().get_tracked(pubkey_hex).map(|c| c.0)
}

/// Insert a rating into the cache (dirties only `pubkey_hex`).
pub fn upsert_rating(pubkey_hex: String, rating: Rating) {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus::core::Runtime::try_current().is_some() {
        RATINGS.resolve().insert_entry(pubkey_hex, CachedRating(rating));
    }
}

/// Clear the ratings cache (e.g., on logout).
pub fn clear_ratings() {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus::core::Runtime::try_current().is_some() {
        RATINGS.resolve().clear_entries();
    }
}

/// Format a rating as a star string (e.g., "★★★☆☆" for 3.0).
#[cfg(test)]
pub fn format_stars(rating: f64) -> String {
    let rounded = rating.round() as u8;
    let stars: String = (1..=5)
        .map(|i| if i <= rounded { '★' } else { '☆' })
        .collect();
    stars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_stars() {
        assert_eq!(format_stars(5.0), "★★★★★");
        assert_eq!(format_stars(4.5), "★★★★★");
        assert_eq!(format_stars(4.0), "★★★★☆");
        assert_eq!(format_stars(3.2), "★★★☆☆");
        assert_eq!(format_stars(0.0), "☆☆☆☆☆");
        assert_eq!(format_stars(1.0), "★☆☆☆☆");
    }

    #[test]
    fn test_record_peer_reputation_mapping() {
        // No reputation → no snapshot.
        let bare = mostro_core::prelude::Peer::new("abc123".to_string(), None);
        assert!(peer_reputation_snapshot(&bare).is_none());

        // With reputation → normalized hex key + aggregate mapping.
        let pk = PublicKey::from_hex(
            "82fa8cb978b43c79b2156585bac2c011176a21d2aead6d9f7c575c005be88390",
        )
        .unwrap();
        let info = mostro_core::prelude::UserInfo {
            rating: 4.6,
            reviews: 21,
            operating_days: 90,
            since: None,
        };
        let peer = mostro_core::prelude::Peer::new(pk.to_hex(), Some(info));
        let (hex, rating) = peer_reputation_snapshot(&peer).expect("snapshot");
        assert_eq!(hex, pk.to_hex());
        assert_eq!(rating.total_reviews, 21);
        assert!((rating.total_rating - 4.6).abs() < f64::EPSILON);
        assert_eq!(rating.last_rating, 5);

        // Unparseable pubkey → no snapshot.
        let junk = mostro_core::prelude::Peer::new("not-a-pubkey".to_string(), Some(
            mostro_core::prelude::UserInfo {
                rating: 3.0,
                reviews: 1,
                operating_days: 1,
                since: None,
            },
        ));
        assert!(peer_reputation_snapshot(&junk).is_none());
    }

    #[test]
    fn test_rating_filter_shape() {
        let pk = PublicKey::from_hex(
            "82fa8cb978b43c79b2156585bac2c011176a21d2aead6d9f7c575c005be88390",
        )
        .unwrap();
        let f = rating_filter(pk, "abcdef1234");
        assert!(f.kinds.is_some());
        assert!(f.authors.is_some());
        // generic_tags contains the d-tag identifier; verify the filter
        // has at least one tag entry.
        assert!(!f.generic_tags.is_empty());
    }

    #[test]
    fn test_rating_filter_batch_shape() {
        let pk = PublicKey::from_hex(
            "82fa8cb978b43c79b2156585bac2c011176a21d2aead6d9f7c575c005be88390",
        )
        .unwrap();
        let pks = vec!["abc".to_string(), "def".to_string()];
        let f = rating_filter_batch(pk, &pks);
        assert!(f.kinds.is_some());
        assert!(!f.generic_tags.is_empty());
    }

    #[test]
    fn test_parse_rating_event_accepts_real_daemon_tags_and_rejects_spoofed_or_invalid_sig() {
        let daemon = Keys::generate();
        let attacker = Keys::generate();
        let rated_user_hex = Keys::generate().public_key().to_hex();

        // Real upstream `mostrod` tag shape: `d` + `Rating::to_tags()` + `days`,
        // WITHOUT `["y", "mostro"]`.
        let rating = Rating::new(14, 4.75, 5, 3, 5).with_since(1_767_225_600);
        let mut tags: Vec<Tag> = vec![Tag::identifier(rated_user_hex.clone())];
        tags.extend(rating.to_tags());
        tags.push(Tag::custom("days", vec!["42".to_string()]));

        let real_event = EventBuilder::new(Kind::Custom(RATING_EVENT_KIND), "")
            .tags(tags.clone())
            .custom_created_at(Timestamp::from(1_770_000_000))
            .finalize(&daemon)
            .expect("sign real daemon rating event");

        let (parsed_pk, parsed_rating) =
            parse_rating_event(&real_event, &daemon.public_key()).expect("must accept real daemon event without y=mostro");
        assert_eq!(parsed_pk, rated_user_hex);
        assert_eq!(parsed_rating.total_reviews, 14);
        assert!((parsed_rating.total_rating - 4.75).abs() < f64::EPSILON);
        assert_eq!(parsed_rating.last_rating, 5);
        assert_eq!(parsed_rating.min_rate, 3);
        assert_eq!(parsed_rating.max_rate, 5);
        assert_eq!(parsed_rating.since, Some(1_767_225_600));

        // Optional `["y", "mostro"]` tag must also be accepted.
        let mut tags_with_y = tags.clone();
        tags_with_y.push(Tag::custom("y", vec!["mostro".to_string()]));
        let event_with_y = EventBuilder::new(Kind::Custom(RATING_EVENT_KIND), "")
            .tags(tags_with_y)
            .custom_created_at(Timestamp::from(1_770_000_001))
            .finalize(&daemon)
            .expect("sign event with optional y tag");
        assert!(parse_rating_event(&event_with_y, &daemon.public_key()).is_some());

        // Spoofed author (validly signed by attacker, NOT daemon) must be rejected.
        let spoofed = EventBuilder::new(Kind::Custom(RATING_EVENT_KIND), "")
            .tags(tags.clone())
            .custom_created_at(Timestamp::from(1_770_000_002))
            .finalize(&attacker)
            .expect("sign attacker event");
        assert!(
            parse_rating_event(&spoofed, &daemon.public_key()).is_none(),
            "spoofed-author rating event must be rejected"
        );

        // Tampered event (matches daemon pubkey, invalid signature) must be rejected.
        let mut tampered = real_event.clone();
        tampered.content = "tampered".to_string();
        assert!(
            parse_rating_event(&tampered, &daemon.public_key()).is_none(),
            "invalid-signature rating event must be rejected"
        );

        // Event missing `["z", "rating"]` must be rejected.
        let no_z_tags: Vec<Tag> = tags
            .into_iter()
            .filter(|t| t.kind() != "z")
            .collect();
        let no_z_event = EventBuilder::new(Kind::Custom(RATING_EVENT_KIND), "")
            .tags(no_z_tags)
            .custom_created_at(Timestamp::from(1_770_000_003))
            .finalize(&daemon)
            .expect("sign no-z event");
        assert!(
            parse_rating_event(&no_z_event, &daemon.public_key()).is_none(),
            "rating event missing z=rating must be rejected"
        );
    }
}
