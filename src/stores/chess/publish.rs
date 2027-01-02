use std::collections::HashMap;

use nostr_sdk::prelude::{EventBuilder, EventId, Kind, PublicKey, Tag};

use super::jester::JesterContent;
use super::types::ChessColor;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nips::chess::{KIND_CHESS_PGN, KIND_JESTER, JESTER_START_POSITION_HASH};

fn build_challenge_tags(rs_color: rschess::Color, opponent: Option<PublicKey>) -> Vec<Tag> {
    let mut tags = match opponent {
        // Direct / private challenge: emit the opponent's private start ref + `p` tag ONLY;
        // NEVER include the public open-lobby sentinel (`JESTER_START_POSITION_HASH`).
        Some(ref pk) => vec![
            Tag::custom(
                "e",
                vec![crate::utils::nips::chess::jester_private_start_ref(
                    &pk.to_hex(),
                )],
            ),
            Tag::public_key(*pk),
        ],
        // Public open challenge: tag the public lobby sentinel only.
        None => vec![Tag::custom("e", vec![JESTER_START_POSITION_HASH.to_string()])],
    };
    let color_label = match rs_color {
        rschess::Color::White => "White",
        rschess::Color::Black => "Black",
    };
    let alt = if opponent.is_some() {
        format!("Chess challenge (plays {})", color_label)
    } else {
        format!("Open chess challenge (plays {})", color_label)
    };
    tags.push(Tag::custom("alt", vec![alt]));
    tags
}

fn build_move_tags(
    start_event_id: &EventId,
    head_event_id: &EventId,
    opponent: Option<&PublicKey>,
) -> Vec<Tag> {
    // Per Jester v0, every move event emits two `e` tags: `[start_id, head_id]`.
    // On ply 1 (`head_event_id == start_event_id`), this emits `[start_id, start_id]`.
    let mut tags = vec![
        Tag::custom("e", vec![start_event_id.to_hex()]),
        Tag::custom("e", vec![head_event_id.to_hex()]),
    ];
    if let Some(opp) = opponent {
        tags.push(Tag::public_key(*opp));
    }
    tags
}

fn build_control_tags(start_event_id: &EventId, opponent: &PublicKey) -> Vec<Tag> {
    vec![
        Tag::custom("e", vec![start_event_id.to_hex()]),
        Tag::public_key(*opponent),
    ]
}

pub async fn publish_challenge(
    color: ChessColor,
    opponent: Option<PublicKey>,
) -> Result<EventId, String> {
    let rs_color = match color {
        ChessColor::White => rschess::Color::White,
        ChessColor::Black => rschess::Color::Black,
    };
    let content = JesterContent::new_start(rs_color);
    let tags = build_challenge_tags(rs_color, opponent);

    let builder = EventBuilder::new(Kind::Custom(KIND_JESTER), content.to_json()).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    let event_id = event.id;
    let _ = publish_queue::enqueue(
        event,
        QueueEventType::Other("ChessChallenge".to_string()),
        Some(super::chess_config::chess_relay_urls()),
        HashMap::new(),
    )
    .await;
    Ok(event_id)
}

/// Publish a Jester v0 chess move (`content.kind = 1`).
///
/// Always emits two `e` tags `[start_id, head_id]` (`[start_id, start_id]` for
/// ply 1 when `head_event_id == start_event_id`, and `[start_id, prev_move_id]`
/// for subsequent plies), with optional opponent `p` tag so White can play ply 1
/// on an open challenge before Black joins.
pub async fn publish_move(
    start_event_id: &EventId,
    head_event_id: &EventId,
    opponent: Option<&PublicKey>,
    content: JesterContent,
) -> Result<EventId, String> {
    let tags = build_move_tags(start_event_id, head_event_id, opponent);

    let builder = EventBuilder::new(Kind::Custom(KIND_JESTER), content.to_json()).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    let event_id = event.id;
    let _ = publish_queue::enqueue(
        event,
        QueueEventType::Other("ChessMove".to_string()),
        Some(super::chess_config::chess_relay_urls()),
        HashMap::new(),
    )
    .await;
    Ok(event_id)
}

/// Publish an upstream-compatible Jester v0 control/chat payload (`content.kind = 2`
/// — draw offers, resignations, draw agreements, abandonment claims) tagging ONLY
/// the game's `start_event_id` and opponent `p`-tag so upstream move trees are never disrupted.
pub async fn publish_game_control(
    start_event_id: &EventId,
    opponent: &PublicKey,
    content: JesterContent,
) -> Result<EventId, String> {
    let tags = build_control_tags(start_event_id, opponent);

    let builder = EventBuilder::new(Kind::Custom(KIND_JESTER), content.to_json()).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    let event_id = event.id;
    let _ = publish_queue::enqueue(
        event,
        QueueEventType::Other("ChessEnd".to_string()),
        Some(super::chess_config::chess_relay_urls()),
        HashMap::new(),
    )
    .await;
    Ok(event_id)
}

pub async fn publish_game_end(
    start_event_id: &EventId,
    opponent: &PublicKey,
    content: JesterContent,
) -> Result<EventId, String> {
    publish_game_control(start_event_id, opponent, content).await
}

pub async fn publish_pgn_game(
    pgn_content: String,
    opponent: Option<PublicKey>,
    alt: String,
    source_game_id: Option<EventId>,
) -> Result<EventId, String> {
    let mut tags = vec![Tag::custom("alt", vec![alt])];
    if let Some(pk) = opponent {
        tags.push(Tag::public_key(pk));
    }
    if let Some(game_id) = source_game_id {
        tags.push(Tag::event(game_id));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_CHESS_PGN), pgn_content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    let event_id = event.id;
    let _ = publish_queue::enqueue(
        event,
        QueueEventType::Other("ChessPGN".to_string()),
        Some(super::chess_config::chess_relay_urls()),
        HashMap::new(),
    )
    .await;
    Ok(event_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr_sdk::prelude::Keys;

    #[test]
    fn private_challenge_omits_public_lobby_sentinel_and_tags_opponent() {
        let opp = Keys::generate().public_key();
        let opp_hex = opp.to_hex();
        let private_tags = build_challenge_tags(rschess::Color::White, Some(opp));
        let expected_private_ref =
            crate::utils::nips::chess::jester_private_start_ref(&opp_hex);

        let e_vals: Vec<&str> = private_tags
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content())
            .collect();
        let p_vals: Vec<&str> = private_tags
            .iter()
            .filter(|t| t.kind() == "p")
            .filter_map(|t| t.content())
            .collect();

        assert_eq!(e_vals, vec![expected_private_ref.as_str()]);
        assert!(!e_vals.contains(&JESTER_START_POSITION_HASH));
        assert_eq!(p_vals, vec![opp_hex.as_str()]);

        let open_tags = build_challenge_tags(rschess::Color::Black, None);
        let open_e: Vec<&str> = open_tags
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(open_e, vec![JESTER_START_POSITION_HASH]);
        assert!(!open_tags.iter().any(|t| t.kind() == "p"));
    }

    #[test]
    fn move_and_control_tags_match_jester_v0_schema() {
        let start_id = EventId::from_byte_array([1u8; 32]);
        let ply1_id = EventId::from_byte_array([2u8; 32]);
        let start_hex = start_id.to_hex();
        let ply1_hex = ply1_id.to_hex();
        let opp = Keys::generate().public_key();

        // Ply 1 open challenge: 2 e-tags `[start_id, start_id]`, no p-tag.
        let ply1_open = build_move_tags(&start_id, &start_id, None);
        let ply1_e: Vec<&str> = ply1_open
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(ply1_e, vec![start_hex.as_str(), start_hex.as_str()]);
        assert!(!ply1_open.iter().any(|t| t.kind() == "p"));

        // Ply 2: 2 e-tags `[start_id, ply1_id]` + opponent p-tag.
        let ply2 = build_move_tags(&start_id, &ply1_id, Some(&opp));
        let ply2_e: Vec<&str> = ply2
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(ply2_e, vec![start_hex.as_str(), ply1_hex.as_str()]);

        // Control event (draw offer / terminal): 1 e-tag `[start_id]` + opponent p-tag.
        let ctrl = build_control_tags(&start_id, &opp);
        let ctrl_e: Vec<&str> = ctrl
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(ctrl_e, vec![start_hex.as_str()]);
    }
}
