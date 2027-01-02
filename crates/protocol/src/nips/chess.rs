pub const KIND_JESTER: u16 = 30;
pub const KIND_CHESS_PGN: u16 = 64;

pub const JESTER_START_POSITION_HASH: &str =
    "b1791d7fc9ae3d38966568c257ffb3a02cbf8394cdb4805bc70f64fc3c0b6879";

pub const CHESS_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
    "wss://offchain.pub",
];

pub const CHALLENGE_WINDOW_SECS: u64 = 86_400;

pub const JESTER_ID_PREFIX: &str = "jester";

pub fn jester_private_start_ref(opponent_hex: &str) -> String {
    use sha2::{Digest, Sha256};
    let normalized = opponent_hex.trim().to_ascii_lowercase();
    let hash1 = Sha256::digest(normalized.as_bytes());
    let hash1_hex = hex::encode(hash1);
    let combined = format!("{}{}", hash1_hex, JESTER_START_POSITION_HASH);
    let hash2 = Sha256::digest(combined.as_bytes());
    hex::encode(hash2)
}

pub fn jester_id_to_game_id(jester_id: &str) -> Option<String> {
    let (hrp, data) = bech32::decode(jester_id).ok()?;
    if hrp.as_str() != JESTER_ID_PREFIX {
        return None;
    }
    Some(hex::encode(data))
}

pub fn parse_game_id(input: &str) -> Option<String> {
    if input.starts_with("jester1") {
        jester_id_to_game_id(input)
    } else {
        Some(input.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jester_private_start_ref_normalizes_case_and_whitespace() {
        let lower = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let upper = lower.to_ascii_uppercase();
        let padded = format!("  {}  ", upper);

        let ref_lower = jester_private_start_ref(lower);
        let ref_upper = jester_private_start_ref(&upper);
        let ref_padded = jester_private_start_ref(&padded);

        assert_eq!(ref_lower.len(), 64);
        assert_eq!(ref_lower, ref_upper);
        assert_eq!(ref_lower, ref_padded);
    }
}
