//! Re-exports declarative feed definitions from `nostrblue-core` plus the
//! Home-feed optimistic-post admission check coupled to `feeds::classify`.

pub use nostrblue_core::feed_definition::{
    FeedDefinition, FeedSortOrder, FeedSource, HomeContentTypes, HomeFeedSettings,
};

/// Whether an optimistic newly published post by `viewer_pubkey_hex` belongs
/// in this custom feed (prevents own notes leaking into unrelated topic,
/// author, or relay custom feeds).
pub fn accepts_own_optimistic_post(
    def: &FeedDefinition,
    event: &nostr::event::Event,
    viewer_pubkey_hex: &str,
) -> bool {
    let rules = crate::feeds::classify::DynamicFeedRules::from_definition(def);
    if crate::feeds::classify::classify_event_dynamic(event, &rules).is_none() {
        return false;
    }
    if def.sources.is_empty() {
        return true;
    }
    let mut has_author_pool = false;
    let mut matches_author_pool = false;
    let mut has_global_or_tag_pool = false;
    for src in &def.sources {
        match src {
            FeedSource::Following => {
                has_author_pool = true;
                matches_author_pool = true;
            }
            FeedSource::Authors { pubkeys } => {
                has_author_pool = true;
                if pubkeys
                    .iter()
                    .any(|pk| pk.eq_ignore_ascii_case(viewer_pubkey_hex))
                {
                    matches_author_pool = true;
                }
            }
            FeedSource::PeopleList { .. } => {
                has_author_pool = true;
            }
            FeedSource::Global
            | FeedSource::Hashtags { .. }
            | FeedSource::InterestSet { .. }
            | FeedSource::Geohash { .. } => {
                has_global_or_tag_pool = true;
            }
            FeedSource::Relay { .. } | FeedSource::RelaySet { .. } | FeedSource::Dvm { .. } => {}
        }
    }
    if !has_global_or_tag_pool && !matches_author_pool {
        return false;
    }
    let geohashes = def.geohash_prefixes();
    if !geohashes.is_empty() {
        let has_geo = event.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("g")
                && s.get(1)
                    .is_some_and(|v| geohashes.iter().any(|g| v.eq_ignore_ascii_case(g)))
        });
        if !has_geo {
            return false;
        }
    }
    !(has_author_pool && !matches_author_pool && !has_global_or_tag_pool)
}
