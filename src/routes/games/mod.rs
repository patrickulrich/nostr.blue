#[cfg(feature = "chess")]
pub mod chess;
pub mod game_detail;
pub mod game_submit;
pub mod hub;
pub mod leaderboard_table;
pub mod score_ticker;

#[cfg(feature = "chess")]
pub use chess::{ChessGameDetail, ChessGameNew, ChessHome};
pub use game_detail::GameDetail;
pub use game_submit::GameSubmit;
pub use hub::GamesHub;
