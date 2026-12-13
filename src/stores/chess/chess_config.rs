use crate::utils::nips::chess::CHESS_RELAYS;

pub fn chess_relay_urls() -> Vec<String> {
    CHESS_RELAYS.iter().map(|s| s.to_string()).collect()
}



