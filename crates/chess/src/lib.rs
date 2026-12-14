//! Headless Nostr chess (Jester kind 30 + PGN kind 64) engine for nostr.blue.
//! Zero Dioxus UI dependencies so chess rules, move validation, and event-graph
//! reconstruction compile and test in seconds.

pub mod chess_config;
pub mod filter_builder;
pub mod game_state;
pub mod jester;
pub mod state_reconstructor;
pub mod types;

#[cfg(test)]
mod tests {
    use super::game_state::GameState;
    use super::jester::{JesterContent, JESTER_CONTENT_KIND_START};

    #[test]
    fn jester_start_roundtrips_json() {
        let start = JesterContent::new_start(rschess::Color::White);
        let json = start.to_json();
        let parsed = JesterContent::parse(&json).expect("parse");
        assert_eq!(parsed.kind, JESTER_CONTENT_KIND_START);
        assert_eq!(parsed.player_color.as_deref(), Some("white"));
    }

    #[test]
    fn game_state_replays_opening_moves() {
        let mut gs = GameState::new_game();
        assert!(gs.make_move_san("e4").is_ok());
        assert!(gs.make_move_san("e5").is_ok());
        assert_eq!(gs.san_list(), &["e4", "e5"]);
    }
}
