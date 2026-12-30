use nostr::event::{EventId, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::{PublicKey};
use nostr::types::time::{Timestamp};

use nostrblue_protocol::chess::{
    KIND_JESTER, JESTER_START_POSITION_HASH, CHALLENGE_WINDOW_SECS,
};

/// Correspondence lookback window (30 days) for personal games so active
/// multi-day games are not dropped after 24 hours.
pub const PERSONAL_GAMES_WINDOW_SECS: u64 = 30 * 24 * 60 * 60;

pub fn start_event_filter_at(now_secs: u64) -> Filter {
    let since = Timestamp::from(now_secs.saturating_sub(CHALLENGE_WINDOW_SECS));
    Filter::new()
        .kind(Kind::Custom(KIND_JESTER))
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), JESTER_START_POSITION_HASH)
        .since(since)
        .limit(100)
}

pub fn personal_filters_at(pubkey: &PublicKey, now_secs: u64) -> Vec<Filter> {
    let since = Timestamp::from(now_secs.saturating_sub(PERSONAL_GAMES_WINDOW_SECS));
    let author_filter = Filter::new()
        .kind(Kind::Custom(KIND_JESTER))
        .author(*pubkey)
        .since(since)
        .limit(100);
    let p_tag_filter = Filter::new()
        .kind(Kind::Custom(KIND_JESTER))
        .custom_tag(SingleLetterTag::from_char('p').unwrap(), pubkey.to_hex())
        .since(since)
        .limit(100);
    let private_ref = nostrblue_protocol::chess::jester_private_start_ref(&pubkey.to_hex());
    let private_e_tag_filter = Filter::new()
        .kind(Kind::Custom(KIND_JESTER))
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), private_ref)
        .since(since)
        .limit(100);
    vec![author_filter, p_tag_filter, private_e_tag_filter]
}

pub fn game_events_filter(game_id: &EventId) -> Vec<Filter> {
    vec![
        Filter::new()
            .id(*game_id)
            .kind(Kind::Custom(KIND_JESTER))
            .limit(1),
        Filter::new()
            .kind(Kind::Custom(KIND_JESTER))
            .custom_tag(SingleLetterTag::from_char('e').unwrap(), game_id.to_hex())
            .limit(500),
    ]
}

pub fn game_moves_subscription_filter_since(game_id: &EventId, since: Timestamp) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_JESTER))
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), game_id.to_hex())
        .since(since)
}

pub fn active_game_filters(game_ids: &[EventId]) -> Vec<Filter> {
    if game_ids.is_empty() {
        return vec![];
    }
    let ids: Vec<EventId> = game_ids.to_vec();
    let id_strs: Vec<String> = ids.iter().map(|id| id.to_hex()).collect();
    vec![
        Filter::new()
            .ids(ids)
            .kind(Kind::Custom(KIND_JESTER))
            .limit(500),
        Filter::new()
            .kind(Kind::Custom(KIND_JESTER))
            .custom_tags(SingleLetterTag::from_char('e').unwrap(), id_strs)
            .limit(500),
    ]
}


pub fn pgn_games_filter() -> Filter {
    Filter::new()
        .kind(Kind::Custom(64))
        .limit(50)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::key::Keys;

    #[test]
    fn personal_filters_include_author_and_30_day_window() {
        let keys = Keys::generate();
        let now = 1_800_000_000u64;
        let filters = personal_filters_at(&keys.public_key(), now);
        assert_eq!(filters.len(), 3);
        let expected_since = Timestamp::from(now - PERSONAL_GAMES_WINDOW_SECS);
        assert!(filters
            .iter()
            .any(|f| f.authors.as_ref().is_some_and(|a| a.contains(&keys.public_key()))));
        assert!(filters.iter().all(|f| f.since == Some(expected_since)));
    }
}
