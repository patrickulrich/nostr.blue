//! Player gaming profile statistics aggregated across Gamestr (`30762`) /
//! NIP-133 (`33334`) scores and built-in Jester Chess.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;

use nostrblue_protocol::games::{aggregate_leaderboard, GameScore};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerGameStats {
    pub total_scores: usize,
    pub verified_scores: usize,
    pub games_played: usize,
    pub first_place_ranks: usize,
    pub recent_scores: Vec<GameScore>,
}

pub fn compute_player_stats(player_pubkey: &str, all_scores: &[GameScore]) -> PlayerGameStats {
    let mut mine: Vec<GameScore> = all_scores
        .iter()
        .filter(|s| s.pubkey.eq_ignore_ascii_case(player_pubkey))
        .cloned()
        .collect();
    mine.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));

    let unique_games: HashSet<String> = mine.iter().map(|s| s.game_id.clone()).collect();
    let verified_scores = mine.iter().filter(|s| s.verified_developer).count();

    let mut first_place_ranks = 0usize;
    for gid in &unique_games {
        let game_scores: Vec<GameScore> = all_scores
            .iter()
            .filter(|s| &s.game_id == gid)
            .cloned()
            .collect();
        let board = aggregate_leaderboard(&game_scores, false);
        if board
            .first()
            .is_some_and(|row| row.player_pubkey.eq_ignore_ascii_case(player_pubkey))
        {
            first_place_ranks += 1;
        }
    }

    PlayerGameStats {
        total_scores: mine.len(),
        verified_scores,
        games_played: unique_games.len(),
        first_place_ranks,
        recent_scores: mine.into_iter().take(20).collect(),
    }
}
