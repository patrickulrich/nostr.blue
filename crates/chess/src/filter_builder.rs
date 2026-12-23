use nostr::event::{EventId, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::{PublicKey};
use nostr::types::time::{Timestamp};

use nostrblue_protocol::chess::{
    KIND_JESTER, JESTER_START_POSITION_HASH, CHALLENGE_WINDOW_SECS,
};

pub fn start_event_filter_at(now_secs: u64) -> Filter {
    let since = Timestamp::from(now_secs.saturating_sub(CHALLENGE_WINDOW_SECS));
    Filter::new()
        .kind(Kind::Custom(KIND_JESTER))
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), JESTER_START_POSITION_HASH)
        .since(since)
        .limit(100)
}

pub fn personal_filters_at(pubkey: &PublicKey, now_secs: u64) -> Vec<Filter> {
    let since = Timestamp::from(now_secs.saturating_sub(CHALLENGE_WINDOW_SECS));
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
    vec![p_tag_filter, private_e_tag_filter]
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
        .limit(0)
        .since(since)
}

pub fn game_moves_subscription_filter(game_id: &EventId) -> Filter {
    game_moves_subscription_filter_since(game_id, Timestamp::now())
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
