//! Modular Gamestr-aligned Nostr Games directory, leaderboards, gaming live streams,
//! and player statistics stores (zero NIP-82).

pub mod catalog;
pub mod leaderboards;
pub mod live_feed;
pub mod player_stats;

pub use catalog::{
    endorse_game, fetch_games_catalog, get_endorsement_count, get_game_listing,
    list_all_game_listings, GAMES_LOADING,
};
pub use leaderboards::{
    fetch_recent_scores, fetch_scores_for_game, get_scores_for_game, ingest_live_score,
    RECENT_HIGH_SCORES,
};
pub use live_feed::{fetch_gaming_live_streams, GAMING_LIVE_STREAMS};
pub use player_stats::compute_player_stats;
