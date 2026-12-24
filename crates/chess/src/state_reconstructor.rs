use nostr::event::{Event, EventId};
use nostr::key::PublicKey;
use rschess::Color;

use super::game_state::GameState;
use super::jester::{JesterContent, JESTER_CONTENT_KIND_MOVE, JESTER_CONTENT_KIND_START};
use super::types::ViewerRole;

/// Minimum opponent inactivity (3 days) before an abandonment victory claim is valid.
pub const ABANDONMENT_CLAIM_SECS: u64 = 3 * 24 * 60 * 60;

#[derive(Debug, Clone)]
pub struct ReconstructedGameState {
    #[allow(dead_code)]
    pub game_id: EventId,
    pub start_event_id: EventId,
    pub head_event_id: EventId,
    pub last_move_at: u64,
    pub white_pubkey: PublicKey,
    pub black_pubkey: Option<PublicKey>,
    pub viewer_role: ViewerRole,
    pub game_state: GameState,
    #[allow(dead_code)]
    pub move_history: Vec<String>,
    pub result: Option<String>,
    #[allow(dead_code)]
    pub termination: Option<String>,
    pub is_game_over: bool,
    /// Authenticated pubkey of the player with an active draw offer at the current ply.
    pub draw_offered_by: Option<PublicKey>,
    /// Reported FEN from the verified head move event (for optional relay desync check).
    pub reported_head_fen: Option<String>,
}

fn replay_san_history(history: &[String]) -> Option<GameState> {
    let mut gs = GameState::new_game();
    for san in history {
        gs.make_move_san(san).ok()?;
    }
    Some(gs)
}

fn is_terminal_only_event(content: &JesterContent) -> bool {
    matches!(
        content.termination.as_deref(),
        Some("resignation") | Some("draw_agreement") | Some("abandonment")
    )
}

fn resolve_players(
    start_event: &Event,
    start_content: &JesterContent,
    events: &[Event],
) -> (PublicKey, Option<PublicKey>, bool) {
    let challenger_pubkey = start_event.pubkey;
    let challenger_color = match start_content.player_color.as_deref() {
        Some("black") => Color::Black,
        _ => Color::White,
    };

    // If the start event explicitly named an opponent via `p` tag, bind the
    // opponent strictly to that pubkey so no third party can hijack the seat.
    let opponent_pubkey = if let Some(ptag_opp) = get_ptag_opponent(start_event) {
        Some(ptag_opp)
    } else {
        // Open challenge: bind opponent to the earliest legal first-opponent
        // turn move event signed by someone other than the challenger.
        let expected_first_opp_ply = if challenger_color == Color::White { 2 } else { 1 };
        let mut challenger_ply1: Option<Vec<String>> = None;
        if expected_first_opp_ply == 2 {
            // Find the challenger's legal opening move (ply 1) so the first
            // Black response must extend it.
            let mut ply1_candidates: Vec<(&Event, Vec<String>)> = events
                .iter()
                .filter(|e| e.pubkey == challenger_pubkey)
                .filter_map(|e| {
                    let c = JesterContent::parse(&e.content)?;
                    if c.kind != JESTER_CONTENT_KIND_MOVE
                        || is_terminal_only_event(&c)
                        || c.history.len() != 1
                    {
                        return None;
                    }
                    replay_san_history(&c.history)?;
                    Some((e, c.history))
                })
                .collect();
            ply1_candidates.sort_by(|(a, _), (b, _)| {
                a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))
            });
            challenger_ply1 = ply1_candidates.first().map(|(_, h)| h.clone());
        }

        let mut opp_candidates: Vec<&Event> = events
            .iter()
            .filter(|e| e.pubkey != challenger_pubkey)
            .filter(|e| {
                let Some(c) = JesterContent::parse(&e.content) else {
                    return false;
                };
                if c.kind != JESTER_CONTENT_KIND_MOVE
                    || is_terminal_only_event(&c)
                    || c.history.len() != expected_first_opp_ply
                {
                    return false;
                }
                if let Some(ref p1) = challenger_ply1
                    && c.history.first() != p1.first()
                {
                    return false;
                }
                replay_san_history(&c.history).is_some()
            })
            .collect();
        opp_candidates.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
        opp_candidates.first().map(|e| e.pubkey)
    };

    if challenger_color == Color::White {
        (challenger_pubkey, opponent_pubkey, true)
    } else {
        match opponent_pubkey {
            Some(white) => (white, Some(challenger_pubkey), true),
            None => (challenger_pubkey, Some(challenger_pubkey), false),
        }
    }
}

/// Walk the verified alternating-turn move chain starting from ply 1.
///
/// Every ply `n` MUST be signed by `white_pubkey` (odd `n`) or `black_pubkey`
/// (even `n`), extend the verified `n - 1` prefix, and pass full SAN legality
/// verification from the starting board (never trusting unverified FEN).
fn walk_verified_chain<'a>(
    events: &'a [Event],
    white_pubkey: PublicKey,
    black_pubkey: Option<PublicKey>,
    white_seat_bound: bool,
) -> (Vec<&'a Event>, GameState, Vec<String>) {
    let mut parsed_moves: Vec<(&'a Event, JesterContent)> = events
        .iter()
        .filter_map(|e| {
            let c = JesterContent::parse(&e.content)?;
            if c.kind != JESTER_CONTENT_KIND_MOVE || is_terminal_only_event(&c) {
                return None;
            }
            if c.history.is_empty() {
                return None;
            }
            Some((e, c))
        })
        .collect();
    parsed_moves.sort_by(|(a, _), (b, _)| {
        a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))
    });

    let mut chain: Vec<&'a Event> = Vec::new();
    let mut game_state = GameState::new_game();
    let mut verified_history: Vec<String> = Vec::new();

    loop {
        let next_ply = verified_history.len() + 1;
        let expected_signer = if next_ply % 2 == 1 {
            if !white_seat_bound {
                break;
            }
            white_pubkey
        } else {
            let Some(black) = black_pubkey else {
                break;
            };
            black
        };

        let mut next_match: Option<(&'a Event, String)> = None;
        for (ev, content) in &parsed_moves {
            if ev.pubkey != expected_signer || content.history.len() != next_ply {
                continue;
            }
            if content.history[..verified_history.len()] != verified_history[..] {
                continue;
            }
            let next_san = &content.history[next_ply - 1];
            let mut probe = game_state.clone();
            if probe.make_move_san(next_san).is_ok() {
                game_state = probe;
                next_match = Some((*ev, next_san.clone()));
                break;
            }
        }

        match next_match {
            Some((ev, san)) => {
                chain.push(ev);
                verified_history.push(san);
                if game_state.is_game_over() {
                    break;
                }
            }
            None => break,
        }
    }

    (chain, game_state, verified_history)
}

/// Find the latest verified move event belonging to the game's alternating-turn
/// legal move chain. Ignores unverified third-party events, illegal SAN
/// histories, and out-of-turn moves.
pub fn find_best_move_event(events: &[Event]) -> Option<&Event> {
    let start_event = find_start_event(events)?;
    let start_content = JesterContent::parse(&start_event.content)?;
    let (white_pubkey, black_pubkey, white_seat_bound) =
        resolve_players(start_event, &start_content, events);
    let (chain, _, _) = walk_verified_chain(events, white_pubkey, black_pubkey, white_seat_bound);
    chain.last().copied()
}

pub fn find_start_event_by_id<'a>(
    events: &'a [Event],
    expected_game_id: Option<&EventId>,
) -> Option<&'a Event> {
    if let Some(expected_id) = expected_game_id {
        return events.iter().find(|event| {
            event.id == *expected_id
                && JesterContent::parse(&event.content)
                    .map(|c| c.kind == JESTER_CONTENT_KIND_START && c.history.is_empty())
                    .unwrap_or(false)
        });
    }
    events.iter().find(|event| {
        JesterContent::parse(&event.content)
            .map(|c| c.kind == JESTER_CONTENT_KIND_START && c.history.is_empty())
            .unwrap_or(false)
    })
}

pub fn find_start_event(events: &[Event]) -> Option<&Event> {
    find_start_event_by_id(events, None)
}

pub fn get_ptag_opponent(event: &Event) -> Option<PublicKey> {
    event
        .tags
        .iter()
        .find(|t| t.kind() == "p")
        .and_then(|t| t.content())
        .and_then(|pk| PublicKey::from_hex(pk).ok())
        .filter(|pk| *pk != event.pubkey)
}

pub fn reconstruct(
    events: &[Event],
    viewer_pubkey: &PublicKey,
) -> Result<ReconstructedGameState, String> {
    reconstruct_for_game(events, None, Some(viewer_pubkey))
}

pub fn reconstruct_for_game(
    events: &[Event],
    expected_game_id: Option<&EventId>,
    viewer_pubkey: Option<&PublicKey>,
) -> Result<ReconstructedGameState, String> {
    let start_event =
        find_start_event_by_id(events, expected_game_id).ok_or("No start event found")?;
    let start_content =
        JesterContent::parse(&start_event.content).ok_or("Invalid start content")?;

    let (white_pubkey, black_pubkey, white_seat_bound) =
        resolve_players(start_event, &start_content, events);

    let viewer_role = match viewer_pubkey {
        Some(pk) if white_seat_bound && pk == &white_pubkey => ViewerRole::WhitePlayer,
        Some(pk) if black_pubkey.as_ref() == Some(pk) => ViewerRole::BlackPlayer,
        _ => ViewerRole::Spectator,
    };

    let (chain, game_state, move_history) =
        walk_verified_chain(events, white_pubkey, black_pubkey, white_seat_bound);

    let head_event = chain.last().copied().unwrap_or(start_event);
    let head_event_id = head_event.id;
    let last_move_at = head_event.created_at.as_secs();
    let reported_head_fen = chain
        .last()
        .and_then(|ev| JesterContent::parse(&ev.content))
        .and_then(|c| c.fen);

    // Derive board game-over strictly from the verified board state — never
    // trust unverified `content.result` or `content.fen` from remote events.
    let (mut result, mut termination) = if game_state.is_checkmate() {
        let res = if move_history.len() % 2 == 1 {
            "1-0"
        } else {
            "0-1"
        };
        (Some(res.to_string()), Some("checkmate".to_string()))
    } else if game_state.is_game_over() {
        (Some("1/2-1/2".to_string()), Some("draw".to_string()))
    } else {
        (None, None)
    };

    // Determine whether an authorized player has an active draw offer at the current ply
    // (either attached to the latest verified move or sent as a standalone offer at the same ply).
    let mut draw_offered_by: Option<PublicKey> = None;
    if result.is_none() && white_seat_bound && let Some(black_pk) = black_pubkey {
        let mut active_offer: Option<(u64, EventId, PublicKey)> = chain.last().and_then(|ev| {
            let c = JesterContent::parse(&ev.content)?;
            (c.draw_offered == Some(true)).then_some((ev.created_at.as_secs(), ev.id, ev.pubkey))
        });
        for ev in events {
            if ev.pubkey != white_pubkey && ev.pubkey != black_pk {
                continue;
            }
            let Some(c) = JesterContent::parse(&ev.content) else {
                continue;
            };
            if c.kind == JESTER_CONTENT_KIND_MOVE
                && !is_terminal_only_event(&c)
                && c.draw_offered == Some(true)
                && c.history == move_history
                && ev.created_at.as_secs() >= last_move_at
            {
                let candidate = (ev.created_at.as_secs(), ev.id, ev.pubkey);
                if active_offer
                    .as_ref()
                    .is_none_or(|cur| (candidate.0, candidate.1) > (cur.0, cur.1))
                {
                    active_offer = Some(candidate);
                }
            }
        }
        draw_offered_by = active_offer.map(|(_, _, pk)| pk);

        let mut terminal_events: Vec<(&Event, JesterContent)> = events
            .iter()
            .filter(|e| e.pubkey == white_pubkey || e.pubkey == black_pk)
            .filter_map(|e| {
                let c = JesterContent::parse(&e.content)?;
                if c.kind == JESTER_CONTENT_KIND_MOVE && is_terminal_only_event(&c) {
                    Some((e, c))
                } else {
                    None
                }
            })
            .collect();
        terminal_events.sort_by(|(a, _), (b, _)| {
            a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))
        });

        for (ev, content) in terminal_events {
            match (content.termination.as_deref(), content.result.as_deref()) {
                // Only the losing player may sign their own resignation.
                (Some("resignation"), Some("0-1")) if ev.pubkey == white_pubkey => {
                    result = Some("0-1".to_string());
                    termination = Some("resignation".to_string());
                    break;
                }
                (Some("resignation"), Some("1-0")) if ev.pubkey == black_pk => {
                    result = Some("1-0".to_string());
                    termination = Some("resignation".to_string());
                    break;
                }
                // Mutual draw requires an active draw offer from the opponent at the current ply.
                (Some("draw_agreement"), Some("1/2-1/2"))
                    if draw_offered_by.is_some_and(|offerer| offerer != ev.pubkey) =>
                {
                    result = Some("1/2-1/2".to_string());
                    termination = Some("draw_agreement".to_string());
                    break;
                }
                // Abandonment claim requires at least 1 move played, opponent's turn to move,
                // and >= 3 days elapsed since the verified head move timestamp.
                (Some("abandonment"), Some("1-0"))
                    if ev.pubkey == white_pubkey
                        && move_history.len() % 2 == 1
                        && ev.created_at.as_secs().saturating_sub(last_move_at)
                            >= ABANDONMENT_CLAIM_SECS =>
                {
                    result = Some("1-0".to_string());
                    termination = Some("abandonment".to_string());
                    break;
                }
                (Some("abandonment"), Some("0-1"))
                    if ev.pubkey == black_pk
                        && !move_history.is_empty()
                        && move_history.len() % 2 == 0
                        && ev.created_at.as_secs().saturating_sub(last_move_at)
                            >= ABANDONMENT_CLAIM_SECS =>
                {
                    result = Some("0-1".to_string());
                    termination = Some("abandonment".to_string());
                    break;
                }
                _ => {}
            }
        }
    }

    let is_game_over = game_state.is_game_over() || result.is_some();
    if is_game_over {
        draw_offered_by = None;
    }

    Ok(ReconstructedGameState {
        game_id: start_event.id,
        start_event_id: start_event.id,
        head_event_id,
        last_move_at,
        white_pubkey,
        black_pubkey,
        viewer_role,
        game_state,
        move_history,
        result,
        termination,
        is_game_over,
        draw_offered_by,
        reported_head_fen,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;
    use nostr::types::time::Timestamp;

    fn sign_jester(keys: &Keys, content: &JesterContent, tags: Vec<Tag>, ts: u64) -> Event {
        EventBuilder::new(Kind::Custom(30), content.to_json())
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn third_party_cannot_hijack_bound_game_or_forge_fen_and_result() {
        let white = Keys::generate();
        let black = Keys::generate();
        let attacker = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            vec![Tag::public_key(black.public_key())],
            100,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id)],
            110,
        );
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".to_string()]),
            vec![Tag::event(start.id)],
            120,
        );
        // Attacker injects a longer fake history + forged checkmate FEN + forged win.
        let mut fake = JesterContent::new_end(
            "8/8/8/8/8/8/8/K6k w - - 0 1",
            "Qh5#",
            &["e4".into(), "e5".into(), "Bc4".into(), "Nc6".into()],
            "0-1",
            "checkmate",
        );
        fake.result = Some("0-1".to_string());
        let hijack = sign_jester(&attacker, &fake, vec![Tag::event(start.id)], 130);

        // White also attempts to forge Black's resignation ("1-0" signed by White).
        let fake_resign = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into(), "e5".into()], "1-0", "resignation"),
            vec![Tag::event(start.id)],
            140,
        );

        let events = vec![start.clone(), m1, m2.clone(), hijack, fake_resign];
        let state = reconstruct(&events, &white.public_key()).unwrap();
        assert_eq!(state.white_pubkey, white.public_key());
        assert_eq!(state.black_pubkey, Some(black.public_key()));
        assert_eq!(state.move_history, vec!["e4", "e5"]);
        assert_eq!(state.result, None);
        assert!(!state.is_game_over);
        assert_eq!(find_best_move_event(&events).map(|e| e.id), Some(m2.id));
    }

    #[test]
    fn losing_player_can_resign_and_only_valid_alternating_turns_advance() {
        let white = Keys::generate();
        let black = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            vec![Tag::public_key(black.public_key())],
            100,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id)],
            110,
        );
        // White illegally tries to play Black's ply 2 turn.
        let illegal_double = sign_jester(
            &white,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id)],
            115,
        );
        // White validly resigns ("0-1" signed by White).
        let valid_resign = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into()], "0-1", "resignation"),
            vec![Tag::event(start.id)],
            120,
        );

        let state = reconstruct(
            &[start, m1, illegal_double, valid_resign],
            &white.public_key(),
        )
        .unwrap();
        assert_eq!(state.move_history, vec!["e4"]);
        assert_eq!(state.result.as_deref(), Some("0-1"));
        assert_eq!(state.termination.as_deref(), Some("resignation"));
        assert!(state.is_game_over);
    }

    #[test]
    fn abandonment_and_standalone_draw_offer_require_authorized_players_and_elapsed_time() {
        let white = Keys::generate();
        let black = Keys::generate();
        let attacker = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            vec![Tag::public_key(black.public_key())],
            1_000,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id)],
            1_100,
        );
        // Third-party forged draw offer must be ignored.
        let mut fake_draw = JesterContent::new_terminal("", &["e4".into()], "", "");
        fake_draw.termination = None;
        fake_draw.result = None;
        fake_draw.draw_offered = Some(true);
        let forged_offer = sign_jester(&attacker, &fake_draw, vec![Tag::event(start.id)], 1_200);
        let state_forged = reconstruct_for_game(
            &[start.clone(), m1.clone(), forged_offer],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert_eq!(state_forged.draw_offered_by, None);

        // Premature abandonment claim (before 3 days) must be ignored.
        let early_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into()], "1-0", "abandonment"),
            vec![Tag::event(start.id)],
            1_100 + ABANDONMENT_CLAIM_SECS - 1,
        );
        let state_early = reconstruct_for_game(
            &[start.clone(), m1.clone(), early_abandon],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert!(!state_early.is_game_over);

        // Valid abandonment claim after 3 days by White (while Black is to move) settles 1-0.
        let valid_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into()], "1-0", "abandonment"),
            vec![Tag::event(start.id)],
            1_100 + ABANDONMENT_CLAIM_SECS,
        );
        let start_id = start.id;
        let state_abandon = reconstruct_for_game(
            &[start, m1, valid_abandon],
            Some(&start_id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert!(state_abandon.is_game_over);
        assert_eq!(state_abandon.result.as_deref(), Some("1-0"));
        assert_eq!(state_abandon.termination.as_deref(), Some("abandonment"));
    }
}




