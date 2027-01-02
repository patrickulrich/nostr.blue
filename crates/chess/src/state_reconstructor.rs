use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use nostr::event::{Event, EventId};
use nostr::key::PublicKey;
use nostrblue_protocol::chess::{jester_private_start_ref, JESTER_START_POSITION_HASH};
use nostrblue_protocol::CompactSortExt;

use super::game_state::GameState;
use super::jester::{
    JesterContent, JESTER_CONTENT_KIND_CONTROL, JESTER_CONTENT_KIND_MOVE,
    JESTER_CONTENT_KIND_START,
};
use super::types::ViewerRole;

/// Minimum opponent inactivity (3 days) before an abandonment victory claim is valid.
pub const ABANDONMENT_CLAIM_SECS: u64 = 3 * 24 * 60 * 60;

/// Maximum forward clock skew tolerated when validating abandonment claim timestamps
/// against the local wall clock.
pub const MAX_CLOCK_SKEW_SECS: u64 = 5 * 60;

#[derive(Debug, Clone)]
pub struct ReconstructedGameState {
    #[allow(dead_code)]
    pub game_id: EventId,
    pub start_event_id: EventId,
    pub head_event_id: EventId,
    pub last_move_at: u64,
    /// Independent abandonment timer anchor (never earlier than the opponent's last
    /// signed event or any live-observed arrival timestamp for the head move).
    pub abandonment_anchor_at: u64,
    /// True once the side currently to move has signed at least one verified event
    /// in the game (either `start_event` or a move in the verified chain).
    pub opponent_has_participated: bool,
    pub white_pubkey: Option<PublicKey>,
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

impl ReconstructedGameState {
    /// Whether `viewer_role` is currently eligible to claim an abandonment victory
    /// at wall-clock timestamp `now_secs`.
    pub fn can_claim_abandonment_at(&self, now_secs: u64) -> bool {
        if self.is_game_over
            || self.white_pubkey.is_none()
            || self.black_pubkey.is_none()
            || self.move_history.is_empty()
            || !self.opponent_has_participated
            || self.abandonment_anchor_at == 0
        {
            return false;
        }
        let is_my_turn = match self.viewer_role {
            ViewerRole::WhitePlayer => self.move_history.len().is_multiple_of(2),
            ViewerRole::BlackPlayer => !self.move_history.len().is_multiple_of(2),
            ViewerRole::Spectator => false,
        };
        !is_my_turn && now_secs.saturating_sub(self.abandonment_anchor_at) >= ABANDONMENT_CLAIM_SECS
    }
}

fn event_e_tags(event: &Event) -> Vec<&str> {
    event
        .tags
        .iter()
        .filter(|t| t.kind() == "e")
        .filter_map(|t| t.content())
        .collect()
}

/// Verify Jester v0 `e`-tag parent linkage for a move event:
/// - Ply 1 (`prev_move_hex == None`): canonical `[start_id, start_id]` or legacy `[start_id]`
/// - Ply > 1 (`prev_move_hex == Some(prev)`): `[start_id, prev_move_id]`
fn has_valid_move_parent_tags(
    event: &Event,
    start_hex: &str,
    prev_move_hex: Option<&str>,
) -> bool {
    let e_tags = event_e_tags(event);
    match prev_move_hex {
        None => {
            (e_tags.len() == 1 && e_tags[0].eq_ignore_ascii_case(start_hex))
                || (e_tags.len() == 2
                    && e_tags[0].eq_ignore_ascii_case(start_hex)
                    && e_tags[1].eq_ignore_ascii_case(start_hex))
        }
        Some(prev_hex) => {
            e_tags.len() == 2
                && e_tags[0].eq_ignore_ascii_case(start_hex)
                && e_tags[1].eq_ignore_ascii_case(prev_hex)
        }
    }
}

/// Verify that a control / draw / terminal event explicitly references `start_event.id`
/// as its root `e`-tag.
fn has_start_event_tag(event: &Event, start_hex: &str) -> bool {
    event_e_tags(event)
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case(start_hex))
}

/// Returns `true` if `event` carries the public open-lobby Jester start position sentinel.
pub fn has_public_start_sentinel(event: &Event) -> bool {
    event_e_tags(event)
        .iter()
        .any(|val| val.eq_ignore_ascii_case(JESTER_START_POSITION_HASH))
}

/// Returns `true` if `event` carries the private Jester v0 start ref targeting `pubkey`.
pub fn has_private_start_ref_for(event: &Event, pubkey: &PublicKey) -> bool {
    let expected = jester_private_start_ref(&pubkey.to_hex());
    event_e_tags(event)
        .iter()
        .any(|val| val.eq_ignore_ascii_case(&expected))
}

/// Returns `true` iff `event` is a public open-lobby Jester start event
/// (carries `JESTER_START_POSITION_HASH` and does not name a specific opponent via `p`).
pub fn is_public_open_challenge(event: &Event) -> bool {
    JesterContent::parse(&event.content)
        .is_some_and(|c| c.kind == JESTER_CONTENT_KIND_START && c.history.is_empty())
        && has_public_start_sentinel(event)
        && get_ptag_opponent(event).is_none()
}

/// Returns `true` iff `event` is a private / direct Jester start event targeting `pubkey`
/// (either via `p` tag or via the upstream `jester_private_start_ref` `e`-tag).
pub fn is_private_challenge_for(event: &Event, pubkey: &PublicKey) -> bool {
    event.pubkey != *pubkey
        && JesterContent::parse(&event.content)
            .is_some_and(|c| c.kind == JESTER_CONTENT_KIND_START && c.history.is_empty())
        && (get_ptag_opponent(event) == Some(*pubkey) || has_private_start_ref_for(event, pubkey))
}

/// Verify that `content.move` is present and matches the final move appended to
/// `content.history` (accepting matching SAN, equivalent SAN spelling, or UCI notation).
fn move_matches_history_tail(
    pre_board_state: &GameState,
    history_san: &str,
    claimed_mv: Option<&str>,
) -> bool {
    let Some(raw_mv) = claimed_mv.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if raw_mv == history_san {
        return true;
    }
    let board = pre_board_state.current_board();
    let Ok(history_move) = board.san_to_move(history_san) else {
        return false;
    };
    if let Ok(mv_as_san) = board.san_to_move(raw_mv)
        && mv_as_san == history_move
    {
        return true;
    }
    let (ff, fr) = history_move.from_square();
    let (tf, tr) = history_move.to_square();
    let expected_uci = match history_move.special_move_type() {
        Some(rschess::SpecialMoveType::Promotion(pt)) => {
            format!("{ff}{fr}{tf}{tr}{}", char::from(pt).to_ascii_lowercase())
        }
        _ => format!("{ff}{fr}{tf}{tr}"),
    };
    raw_mv.eq_ignore_ascii_case(&expected_uci)
}

fn is_terminal_only_event(content: &JesterContent) -> bool {
    matches!(
        content.termination.as_deref(),
        Some("resignation") | Some("draw_agreement") | Some("abandonment")
    )
}

fn is_control_or_legacy_terminal(content: &JesterContent) -> bool {
    content.kind == JESTER_CONTENT_KIND_CONTROL
        || (content.kind == JESTER_CONTENT_KIND_MOVE && is_terminal_only_event(content))
}

fn is_draw_offer_event(ev: &Event, content: &JesterContent, head_event_id: EventId) -> bool {
    content.draw_offered == Some(true)
        && (content.kind == JESTER_CONTENT_KIND_CONTROL
            || ev.id == head_event_id
            || (content.kind == JESTER_CONTENT_KIND_MOVE
                && content.mv.is_none()
                && !is_terminal_only_event(content)))
}

#[derive(Clone, Copy)]
struct DrawOfferRecord {
    ts: u64,
    id: EventId,
    offerer: PublicKey,
}

struct TerminalRecord<'a> {
    ev: &'a Event,
    content: JesterContent,
}

struct CandidateChain<'a> {
    chain: Vec<&'a Event>,
    game_state: GameState,
    move_history: Vec<String>,
    white_pubkey: Option<PublicKey>,
    black_pubkey: Option<PublicKey>,
    result: Option<String>,
    termination: Option<String>,
    terminal_ts: Option<u64>,
    abandonment_anchor_at: u64,
    opponent_has_participated: bool,
    draw_offered_by: Option<PublicKey>,
}

struct PrefixEval {
    result: Option<String>,
    termination: Option<String>,
    terminal_ts: Option<u64>,
    /// Hard stop: board game-over or mutually-signed draw agreement (no child move can ever extend).
    hard_stop: bool,
    /// Soft cutoff timestamp (valid resignation or abandonment at this prefix): blocks any
    /// child move with `created_at >= cutoff_ts` (or `observed_at >= cutoff_ts`).
    move_cutoff_ts: Option<u64>,
    abandonment_anchor_at: u64,
    opponent_has_participated: bool,
    draw_offered_by: Option<PublicKey>,
}

struct SearchCtx<'a> {
    start_event: &'a Event,
    start_hex: String,
    start_ts: u64,
    declared_black: bool,
    is_open_public: bool,
    ptag_opponent: Option<PublicKey>,
    private_viewer: Option<PublicKey>,
    events: &'a [Event],
    children_by_parent: HashMap<EventId, Vec<(&'a Event, JesterContent)>>,
    terminal_events: Vec<TerminalRecord<'a>>,
    now_secs: Option<u64>,
    observed_at: Option<&'a HashMap<EventId, u64>>,
}

impl<'a> SearchCtx<'a> {
    fn is_allowed_opponent(&self, pk: &PublicKey) -> bool {
        if *pk == self.start_event.pubkey {
            return false;
        }
        if let Some(bound) = self.ptag_opponent {
            *pk == bound
        } else {
            self.is_open_public || has_private_start_ref_for(self.start_event, pk)
        }
    }

    fn clamp_to_now(&self, ts: u64) -> u64 {
        match self.now_secs {
            Some(now) => ts.min(now.saturating_add(MAX_CLOCK_SKEW_SECS)),
            None => ts,
        }
    }

    fn collect_draw_offers(
        &self,
        white_pk: PublicKey,
        black_pk: PublicKey,
        head_event_id: EventId,
        last_move_at: u64,
        move_history: &[String],
    ) -> Vec<DrawOfferRecord> {
        let mut offers = Vec::new();
        for ev in self.events {
            if ev.pubkey != white_pk && ev.pubkey != black_pk {
                continue;
            }
            if ev.id != head_event_id && !has_start_event_tag(ev, &self.start_hex) {
                continue;
            }
            let Some(c) = JesterContent::parse(&ev.content) else {
                continue;
            };
            if is_draw_offer_event(ev, &c, head_event_id)
                && c.history == move_history
                && ev.created_at.as_secs() >= last_move_at
            {
                offers.push(DrawOfferRecord {
                    ts: ev.created_at.as_secs(),
                    id: ev.id,
                    offerer: ev.pubkey,
                });
            }
        }
        offers
    }

    fn evaluate_prefix(
        &self,
        chain: &[&'a Event],
        game_state: &GameState,
        move_history: &[String],
        white_pubkey: Option<PublicKey>,
        black_pubkey: Option<PublicKey>,
    ) -> PrefixEval {
        let head_event = chain.last().copied().unwrap_or(self.start_event);
        let head_event_id = head_event.id;
        let last_move_at = head_event.created_at.as_secs();

        let (mut opponent_has_participated, mut abandonment_anchor_at) = (false, last_move_at);
        if let (Some(white_pk), Some(black_pk)) = (white_pubkey, black_pubkey) {
            let side_to_move_pk = if !move_history.len().is_multiple_of(2) {
                black_pk
            } else {
                white_pk
            };
            opponent_has_participated = self.start_event.pubkey == side_to_move_pk
                || chain.iter().any(|e| e.pubkey == side_to_move_pk);

            // Anchor abandonment strictly to `start_event` + verified move chain + local
            // live-observed arrival timestamps (NEVER arbitrary `kind:2` control/chat events),
            // clamping event timestamps against `now_secs + MAX_CLOCK_SKEW_SECS`.
            let mut opponent_last_ts = if self.start_event.pubkey == side_to_move_pk {
                self.clamp_to_now(self.start_ts)
            } else {
                0
            };
            for ev in chain {
                if ev.pubkey == side_to_move_pk {
                    opponent_last_ts = opponent_last_ts.max(self.clamp_to_now(ev.created_at.as_secs()));
                }
            }
            let observed_head_ts = self
                .observed_at
                .and_then(|map| map.get(&head_event_id).copied())
                .unwrap_or(0);
            abandonment_anchor_at = last_move_at.max(opponent_last_ts).max(observed_head_ts);
        }

        // 1. Authoritative board game-over (checkmate / stalemate / automatic draw).
        if game_state.head_is_checkmate() {
            let res = if !move_history.len().is_multiple_of(2) {
                "1-0"
            } else {
                "0-1"
            };
            return PrefixEval {
                result: Some(res.to_string()),
                termination: Some("checkmate".to_string()),
                terminal_ts: Some(last_move_at),
                hard_stop: true,
                move_cutoff_ts: Some(last_move_at),
                abandonment_anchor_at,
                opponent_has_participated,
                draw_offered_by: None,
            };
        }
        if game_state.head_is_stalemate() {
            return PrefixEval {
                result: Some("1/2-1/2".to_string()),
                termination: Some("stalemate".to_string()),
                terminal_ts: Some(last_move_at),
                hard_stop: true,
                move_cutoff_ts: Some(last_move_at),
                abandonment_anchor_at,
                opponent_has_participated,
                draw_offered_by: None,
            };
        }
        if game_state.head_is_game_over() {
            return PrefixEval {
                result: Some("1/2-1/2".to_string()),
                termination: Some("draw".to_string()),
                terminal_ts: Some(last_move_at),
                hard_stop: true,
                move_cutoff_ts: Some(last_move_at),
                abandonment_anchor_at,
                opponent_has_participated,
                draw_offered_by: None,
            };
        }

        let (Some(white_pk), Some(black_pk)) = (white_pubkey, black_pubkey) else {
            return PrefixEval {
                result: None,
                termination: None,
                terminal_ts: None,
                hard_stop: false,
                move_cutoff_ts: None,
                abandonment_anchor_at,
                opponent_has_participated,
                draw_offered_by: None,
            };
        };

        let offers =
            self.collect_draw_offers(white_pk, black_pk, head_event_id, last_move_at, move_history);
        let draw_offered_by = offers
            .iter()
            .max_by_key(|o| (o.ts, o.id))
            .map(|o| o.offerer);

        for rec in &self.terminal_events {
            let ev = rec.ev;
            if ev.pubkey != white_pk && ev.pubkey != black_pk {
                continue;
            }
            let content = &rec.content;
            let ev_ts = ev.created_at.as_secs();
            match (content.termination.as_deref(), content.result.as_deref()) {
                // Only the losing player may sign their own resignation.
                // Terminate this prefix when history matches (or is empty) and ev_ts >= last_move_at.
                (Some("resignation"), Some("0-1"))
                    if ev.pubkey == white_pk
                        && ev_ts >= self.start_ts
                        && ev_ts >= last_move_at
                        && (content.history.is_empty() || content.history == move_history) =>
                {
                    return PrefixEval {
                        result: Some("0-1".to_string()),
                        termination: Some("resignation".to_string()),
                        terminal_ts: Some(ev_ts),
                        hard_stop: false,
                        move_cutoff_ts: Some(ev_ts),
                        abandonment_anchor_at,
                        opponent_has_participated,
                        draw_offered_by: None,
                    };
                }
                (Some("resignation"), Some("1-0"))
                    if ev.pubkey == black_pk
                        && ev_ts >= self.start_ts
                        && ev_ts >= last_move_at
                        && (content.history.is_empty() || content.history == move_history) =>
                {
                    return PrefixEval {
                        result: Some("1-0".to_string()),
                        termination: Some("resignation".to_string()),
                        terminal_ts: Some(ev_ts),
                        hard_stop: false,
                        move_cutoff_ts: Some(ev_ts),
                        abandonment_anchor_at,
                        opponent_has_participated,
                        draw_offered_by: None,
                    };
                }
                // Mutual draw agreement: valid against ANY opponent draw offer at this
                // exact ply with `last_move_at <= offer_ts <= ev_ts` (never voidable by a
                // subsequent `draw_offered: true` event or later move).
                (Some("draw_agreement"), Some("1/2-1/2"))
                    if content.history == move_history
                        && ev_ts >= last_move_at
                        && offers.iter().any(|offer| {
                            offer.offerer != ev.pubkey
                                && offer.ts >= last_move_at
                                && offer.ts <= ev_ts
                        }) =>
                {
                    return PrefixEval {
                        result: Some("1/2-1/2".to_string()),
                        termination: Some("draw_agreement".to_string()),
                        terminal_ts: Some(ev_ts),
                        hard_stop: true,
                        move_cutoff_ts: Some(ev_ts),
                        abandonment_anchor_at,
                        opponent_has_participated,
                        draw_offered_by: None,
                    };
                }
                // Abandonment claim: FAIL CLOSED whenever `now_secs` is `None`.
                (Some("abandonment"), Some("1-0"))
                    if ev.pubkey == white_pk
                        && !move_history.len().is_multiple_of(2)
                        && opponent_has_participated
                        && content.history == move_history
                        && self
                            .now_secs
                            .is_some_and(|now| ev_ts <= now.saturating_add(MAX_CLOCK_SKEW_SECS))
                        && ev_ts.saturating_sub(abandonment_anchor_at) >= ABANDONMENT_CLAIM_SECS =>
                {
                    return PrefixEval {
                        result: Some("1-0".to_string()),
                        termination: Some("abandonment".to_string()),
                        terminal_ts: Some(ev_ts),
                        hard_stop: false,
                        move_cutoff_ts: Some(ev_ts),
                        abandonment_anchor_at,
                        opponent_has_participated,
                        draw_offered_by: None,
                    };
                }
                (Some("abandonment"), Some("0-1"))
                    if ev.pubkey == black_pk
                        && !move_history.is_empty()
                        && move_history.len().is_multiple_of(2)
                        && opponent_has_participated
                        && content.history == move_history
                        && self
                            .now_secs
                            .is_some_and(|now| ev_ts <= now.saturating_add(MAX_CLOCK_SKEW_SECS))
                        && ev_ts.saturating_sub(abandonment_anchor_at) >= ABANDONMENT_CLAIM_SECS =>
                {
                    return PrefixEval {
                        result: Some("0-1".to_string()),
                        termination: Some("abandonment".to_string()),
                        terminal_ts: Some(ev_ts),
                        hard_stop: false,
                        move_cutoff_ts: Some(ev_ts),
                        abandonment_anchor_at,
                        opponent_has_participated,
                        draw_offered_by: None,
                    };
                }
                _ => {}
            }
        }

        PrefixEval {
            result: None,
            termination: None,
            terminal_ts: None,
            hard_stop: false,
            move_cutoff_ts: None,
            abandonment_anchor_at,
            opponent_has_participated,
            draw_offered_by,
        }
    }

    fn apply_fallback_resignation(&self, candidate: &mut CandidateChain<'a>) {
        if candidate.result.is_some() {
            return;
        }
        let (Some(white_pk), Some(black_pk)) = (candidate.white_pubkey, candidate.black_pubkey)
        else {
            return;
        };
        for rec in &self.terminal_events {
            let ev = rec.ev;
            let ev_ts = ev.created_at.as_secs();
            if ev_ts < self.start_ts {
                continue;
            }
            match (
                rec.content.termination.as_deref(),
                rec.content.result.as_deref(),
            ) {
                (Some("resignation"), Some("0-1")) if ev.pubkey == white_pk => {
                    candidate.result = Some("0-1".to_string());
                    candidate.termination = Some("resignation".to_string());
                    candidate.terminal_ts = Some(ev_ts);
                    candidate.draw_offered_by = None;
                    return;
                }
                (Some("resignation"), Some("1-0")) if ev.pubkey == black_pk => {
                    candidate.result = Some("1-0".to_string());
                    candidate.termination = Some("resignation".to_string());
                    candidate.terminal_ts = Some(ev_ts);
                    candidate.draw_offered_by = None;
                    return;
                }
                _ => {}
            }
        }
    }
}

/// Compare two verified candidate chains:
/// 1. Longest verified alternating-turn chain wins.
/// 2. At equal length, a verified terminal state beats a non-terminal branch;
///    between two terminal states, earlier `terminal_ts` wins.
/// 3. Lexicographically earliest `(created_at, EventId)` at the first diverging fork ply wins.
fn is_better_candidate(candidate: &CandidateChain<'_>, best: &CandidateChain<'_>) -> bool {
    match candidate.chain.len().cmp(&best.chain.len()) {
        Ordering::Greater => return true,
        Ordering::Less => return false,
        Ordering::Equal => {}
    }
    match candidate.result.is_some().cmp(&best.result.is_some()) {
        Ordering::Greater => return true,
        Ordering::Less => return false,
        Ordering::Equal => {}
    }
    if candidate.result.is_some()
        && let (Some(c_ts), Some(b_ts)) = (candidate.terminal_ts, best.terminal_ts)
    {
        match b_ts.cmp(&c_ts) {
            Ordering::Greater => return true,
            Ordering::Less => return false,
            Ordering::Equal => {}
        }
    }
    for (c_ev, b_ev) in candidate.chain.iter().zip(best.chain.iter()) {
        match (b_ev.created_at, b_ev.id).cmp(&(c_ev.created_at, c_ev.id)) {
            Ordering::Greater => return true,
            Ordering::Less => return false,
            Ordering::Equal => {}
        }
    }
    false
}

/// Resolve the unique parent `EventId` of a move event (`start_event.id` for ply 1;
/// `prev_move_id` for ply > 1) so the move graph is a strict tree where each event
/// is visited at most once during DFS (`O(M)` total work).
fn extract_move_parent_id(
    ev: &Event,
    start_id: EventId,
    start_hex: &str,
    ply: usize,
) -> Option<EventId> {
    let e_tags = event_e_tags(ev);
    if ply == 1 {
        has_valid_move_parent_tags(ev, start_hex, None).then_some(start_id)
    } else if e_tags.len() == 2 && e_tags[0].eq_ignore_ascii_case(start_hex) {
        let prev_id = EventId::from_hex(e_tags[1]).ok()?;
        (prev_id != start_id).then_some(prev_id)
    } else {
        None
    }
}

fn build_search_ctx<'a>(
    events: &'a [Event],
    start_event: &'a Event,
    start_content: &JesterContent,
    viewer_pubkey: Option<&PublicKey>,
    now_secs: Option<u64>,
    observed_at: Option<&'a HashMap<EventId, u64>>,
) -> SearchCtx<'a> {
    let start_hex = start_event.id.to_hex();
    let start_ts = start_event.created_at.as_secs();
    let is_open_public = is_public_open_challenge(start_event);
    let ptag_opponent = get_ptag_opponent(start_event);
    let declared_black = start_content.player_color.as_deref() == Some("black");
    let private_viewer = if ptag_opponent.is_none()
        && !is_open_public
        && let Some(viewer) = viewer_pubkey
        && *viewer != start_event.pubkey
        && has_private_start_ref_for(start_event, viewer)
    {
        Some(*viewer)
    } else {
        None
    };

    let mut children_by_parent: HashMap<EventId, Vec<(&'a Event, JesterContent)>> = HashMap::new();
    let mut terminal_events: Vec<TerminalRecord<'a>> = Vec::new();
    for ev in events {
        let Some(c) = JesterContent::parse(&ev.content) else {
            continue;
        };
        if is_control_or_legacy_terminal(&c) && is_terminal_only_event(&c) {
            if has_start_event_tag(ev, &start_hex) {
                terminal_events.push(TerminalRecord { ev, content: c });
            }
            continue;
        }
        if c.kind != JESTER_CONTENT_KIND_MOVE || c.history.is_empty() {
            continue;
        }
        if let Some(parent_id) =
            extract_move_parent_id(ev, start_event.id, &start_hex, c.history.len())
        {
            children_by_parent.entry(parent_id).or_default().push((ev, c));
        }
    }
    for siblings in children_by_parent.values_mut() {
        siblings.sort_compact_by(|(a, _), (b, _)| {
            a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))
        });
    }
    terminal_events.sort_compact_by(|a, b| {
        a.ev.created_at
            .cmp(&b.ev.created_at)
            .then_with(|| a.ev.id.cmp(&b.ev.id))
    });

    SearchCtx {
        start_event,
        start_hex,
        start_ts,
        declared_black,
        is_open_public,
        ptag_opponent,
        private_viewer,
        events,
        children_by_parent,
        terminal_events,
        now_secs,
        observed_at,
    }
}

/// Tree DFS over all parent-linked, alternating-turn, SAN-legal move chains rooted at `start_event`.
///
/// Selects the longest verified alternating-turn chain (binding open-challenge seats to the
/// branch confirmed by the challenger's replies so backdated earlier-ply forks cannot hijack
/// seats or erase checkmates), while halting expansion once checkmate, stalemate, agreed draw,
/// resignation, or valid abandonment is reached at a prefix.
#[allow(clippy::too_many_arguments)]
fn dfs_longest_chain<'a>(
    ctx: &SearchCtx<'a>,
    parent_id: EventId,
    prev_created_at: u64,
    white_pubkey: Option<PublicKey>,
    black_pubkey: Option<PublicKey>,
    chain: &mut Vec<&'a Event>,
    game_state: &GameState,
    move_history: &mut Vec<String>,
    best: &mut Option<CandidateChain<'a>>,
) {
    // Fill an unbound private-challenge seat from the verified viewer preimage if available.
    let eff_white = white_pubkey.or_else(|| {
        if black_pubkey == Some(ctx.start_event.pubkey) {
            ctx.ptag_opponent.or(ctx.private_viewer)
        } else {
            None
        }
    });
    let eff_black = black_pubkey.or_else(|| {
        if white_pubkey == Some(ctx.start_event.pubkey) {
            ctx.ptag_opponent.or(ctx.private_viewer)
        } else {
            None
        }
    });

    let eval = ctx.evaluate_prefix(chain, game_state, move_history, eff_white, eff_black);
    let candidate = CandidateChain {
        chain: chain.clone(),
        game_state: game_state.clone(),
        move_history: move_history.clone(),
        white_pubkey: eff_white,
        black_pubkey: eff_black,
        result: eval.result,
        termination: eval.termination,
        terminal_ts: eval.terminal_ts,
        abandonment_anchor_at: eval.abandonment_anchor_at,
        opponent_has_participated: eval.opponent_has_participated,
        draw_offered_by: eval.draw_offered_by,
    };
    if best
        .as_ref()
        .is_none_or(|cur| is_better_candidate(&candidate, cur))
    {
        *best = Some(candidate);
    }

    if eval.hard_stop {
        return;
    }

    let Some(children) = ctx.children_by_parent.get(&parent_id) else {
        return;
    };

    let next_ply = move_history.len() + 1;
    let is_white_turn = !next_ply.is_multiple_of(2);

    for (ev, content) in children {
        if content.history.len() != next_ply {
            continue;
        }
        let ev_ts = ev.created_at.as_secs();
        // Reject backdated moves earlier than the preceding event.
        if ev_ts < prev_created_at {
            continue;
        }
        // Once resignation or valid abandonment occurred at `cutoff_ts`, no move at or after
        // `cutoff_ts` (or observed after `cutoff_ts`) may extend this prefix.
        if let Some(cutoff_ts) = eval.move_cutoff_ts {
            let observed_after = ctx
                .observed_at
                .and_then(|m| m.get(&ev.id).copied())
                .is_some_and(|obs| obs >= cutoff_ts);
            if ev_ts >= cutoff_ts || observed_after {
                continue;
            }
        }

        // Resolve and verify alternating-turn seat binding for this child branch.
        let (next_white, next_black) = if next_ply == 1 {
            if ev.pubkey == ctx.start_event.pubkey {
                // Challenger plays ply 1 (standard Jester v0, or legacy-black recovery).
                (Some(ctx.start_event.pubkey), ctx.ptag_opponent)
            } else if ctx.declared_black && ctx.is_allowed_opponent(&ev.pubkey) {
                // Legacy `player_color: "black"` start where an authorized opponent plays ply 1.
                (Some(ev.pubkey), Some(ctx.start_event.pubkey))
            } else {
                continue;
            }
        } else if is_white_turn {
            match white_pubkey {
                Some(w) if ev.pubkey == w => (white_pubkey, black_pubkey),
                None if ctx.is_allowed_opponent(&ev.pubkey)
                    && black_pubkey != Some(ev.pubkey) =>
                {
                    (Some(ev.pubkey), black_pubkey)
                }
                _ => continue,
            }
        } else {
            match black_pubkey {
                Some(b) if ev.pubkey == b => (white_pubkey, black_pubkey),
                None if ctx.is_allowed_opponent(&ev.pubkey)
                    && white_pubkey != Some(ev.pubkey) =>
                {
                    (white_pubkey, Some(ev.pubkey))
                }
                _ => continue,
            }
        };

        if content.history[..move_history.len()] != move_history[..] {
            continue;
        }
        let next_san = &content.history[next_ply - 1];
        if !move_matches_history_tail(game_state, next_san, content.mv.as_deref()) {
            continue;
        }
        let mut probe = game_state.clone();
        if probe.make_move_san(next_san).is_err() {
            continue;
        }

        chain.push(*ev);
        move_history.push(next_san.clone());
        dfs_longest_chain(
            ctx,
            ev.id,
            ev_ts,
            next_white,
            next_black,
            chain,
            &probe,
            move_history,
            best,
        );
        move_history.pop();
        chain.pop();
    }
}

fn find_best_verified_chain<'a>(
    events: &'a [Event],
    start_event: &'a Event,
    start_content: &JesterContent,
    viewer_pubkey: Option<&PublicKey>,
    now_secs: Option<u64>,
    observed_at: Option<&'a HashMap<EventId, u64>>,
) -> (CandidateChain<'a>, bool) {
    let ctx = build_search_ctx(
        events,
        start_event,
        start_content,
        viewer_pubkey,
        now_secs,
        observed_at,
    );
    let (init_white, init_black) = if ctx.declared_black {
        (ctx.ptag_opponent.or(ctx.private_viewer), Some(start_event.pubkey))
    } else {
        (Some(start_event.pubkey), ctx.ptag_opponent.or(ctx.private_viewer))
    };

    let mut chain = Vec::new();
    let mut move_history = Vec::new();
    let init_state = GameState::new_game();
    let mut best: Option<CandidateChain<'a>> = None;

    dfs_longest_chain(
        &ctx,
        start_event.id,
        ctx.start_ts,
        init_white,
        init_black,
        &mut chain,
        &init_state,
        &mut move_history,
        &mut best,
    );

    let mut winner = best.unwrap_or_else(|| CandidateChain {
        chain: Vec::new(),
        game_state: GameState::new_game(),
        move_history: Vec::new(),
        white_pubkey: init_white,
        black_pubkey: init_black,
        result: None,
        termination: None,
        terminal_ts: None,
        abandonment_anchor_at: ctx.start_ts,
        opponent_has_participated: false,
        draw_offered_by: None,
    });
    ctx.apply_fallback_resignation(&mut winner);
    (winner, ctx.is_open_public)
}

/// Return the set of event IDs that must NEVER be evicted under spam pressure:
/// the start event, every move in the verified alternating-turn chain, and
/// control/terminal events signed by the bound players referencing `start_event`.
pub fn protected_game_event_ids(
    events: &[Event],
    expected_game_id: Option<&EventId>,
    viewer_pubkey: Option<&PublicKey>,
) -> HashSet<EventId> {
    let mut protected = HashSet::new();
    if let Some(expected_id) = expected_game_id {
        protected.insert(*expected_id);
    }
    let Some(start_event) = find_start_event_by_id(events, expected_game_id) else {
        return protected;
    };
    protected.insert(start_event.id);
    let Some(start_content) = JesterContent::parse(&start_event.content) else {
        return protected;
    };
    let (winner, _) = find_best_verified_chain(
        events,
        start_event,
        &start_content,
        viewer_pubkey,
        None,
        None,
    );
    for ev in &winner.chain {
        protected.insert(ev.id);
    }
    let start_hex = start_event.id.to_hex();
    for ev in events {
        let is_player =
            winner.white_pubkey == Some(ev.pubkey) || winner.black_pubkey == Some(ev.pubkey);
        if is_player
            && has_start_event_tag(ev, &start_hex)
            && JesterContent::parse(&ev.content)
                .is_some_and(|c| is_control_or_legacy_terminal(&c) || c.draw_offered == Some(true))
        {
            protected.insert(ev.id);
        }
    }
    protected
}

/// Find the latest verified move event belonging to the game's alternating-turn
/// legal move chain. Ignores unverified third-party events, illegal SAN
/// histories, unlinked `e`-tags, backdated moves, and out-of-turn moves.
pub fn find_best_move_event(events: &[Event]) -> Option<&Event> {
    let start_event = find_start_event(events)?;
    let start_content = JesterContent::parse(&start_event.content)?;
    let (winner, _) =
        find_best_verified_chain(events, start_event, &start_content, None, None, None);
    winner.chain.last().copied()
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
    reconstruct_for_game_at(events, None, Some(viewer_pubkey), None, None)
}

pub fn reconstruct_for_game(
    events: &[Event],
    expected_game_id: Option<&EventId>,
    viewer_pubkey: Option<&PublicKey>,
) -> Result<ReconstructedGameState, String> {
    reconstruct_for_game_at(events, expected_game_id, viewer_pubkey, None, None)
}

/// Reconstruct verified chess game state with optional wall-clock (`now_secs`) and
/// live-observed event arrival timestamps (`observed_at`) to defeat forged
/// backdated or future-dated abandonment claims.
///
/// Fails closed on abandonment claims whenever `now_secs` is `None`.
pub fn reconstruct_for_game_at(
    events: &[Event],
    expected_game_id: Option<&EventId>,
    viewer_pubkey: Option<&PublicKey>,
    now_secs: Option<u64>,
    observed_at: Option<&HashMap<EventId, u64>>,
) -> Result<ReconstructedGameState, String> {
    let start_event =
        find_start_event_by_id(events, expected_game_id).ok_or("No start event found")?;
    let start_content =
        JesterContent::parse(&start_event.content).ok_or("Invalid start content")?;

    let (winner, is_open_public) = find_best_verified_chain(
        events,
        start_event,
        &start_content,
        viewer_pubkey,
        now_secs,
        observed_at,
    );

    let white_pubkey = winner.white_pubkey;
    let black_pubkey = winner.black_pubkey;
    let viewer_role = match viewer_pubkey {
        Some(pk) if white_pubkey.as_ref() == Some(pk) => ViewerRole::WhitePlayer,
        Some(pk) if black_pubkey.as_ref() == Some(pk) => ViewerRole::BlackPlayer,
        // On a public open challenge, grant an unbound seat to any signed-in viewer
        // who is not already the challenger so they can join by playing their first move.
        Some(_) if is_open_public && white_pubkey.is_none() && black_pubkey.is_some() => {
            ViewerRole::WhitePlayer
        }
        Some(_) if is_open_public && black_pubkey.is_none() && white_pubkey.is_some() => {
            ViewerRole::BlackPlayer
        }
        _ => ViewerRole::Spectator,
    };

    let head_event = winner.chain.last().copied().unwrap_or(start_event);
    let head_event_id = head_event.id;
    let last_move_at = head_event.created_at.as_secs();
    let reported_head_fen = winner
        .chain
        .last()
        .and_then(|ev| JesterContent::parse(&ev.content))
        .and_then(|c| c.fen);

    let is_game_over = winner.game_state.head_is_game_over() || winner.result.is_some();
    let draw_offered_by = if is_game_over {
        None
    } else {
        winner.draw_offered_by
    };

    Ok(ReconstructedGameState {
        game_id: start_event.id,
        start_event_id: start_event.id,
        head_event_id,
        last_move_at,
        abandonment_anchor_at: winner.abandonment_anchor_at,
        opponent_has_participated: winner.opponent_has_participated,
        white_pubkey,
        black_pubkey,
        viewer_role,
        game_state: winner.game_state,
        move_history: winner.move_history,
        result: winner.result,
        termination: winner.termination,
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
    use rschess::Color;

    fn sign_jester(keys: &Keys, content: &JesterContent, tags: Vec<Tag>, ts: u64) -> Event {
        EventBuilder::new(Kind::Custom(30), content.to_json())
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .unwrap()
    }

    fn public_open_tags() -> Vec<Tag> {
        vec![Tag::custom("e", vec![JESTER_START_POSITION_HASH.to_string()])]
    }

    fn private_challenge_tags(opponent: &PublicKey, include_ptag: bool) -> Vec<Tag> {
        let mut tags = vec![Tag::custom(
            "e",
            vec![jester_private_start_ref(&opponent.to_hex())],
        )];
        if include_ptag {
            tags.push(Tag::public_key(*opponent));
        }
        tags
    }

    #[test]
    fn third_party_cannot_hijack_bound_game_or_forge_fen_and_result() {
        let white = Keys::generate();
        let black = Keys::generate();
        let attacker = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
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
            vec![Tag::event(start.id), Tag::event(m1.id)],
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
        let hijack = sign_jester(
            &attacker,
            &fake,
            vec![Tag::event(start.id), Tag::event(m2.id)],
            130,
        );

        // White also attempts to forge Black's resignation ("1-0" signed by White).
        let fake_resign = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into(), "e5".into()], "1-0", "resignation"),
            vec![Tag::event(start.id)],
            140,
        );

        let events = vec![start.clone(), m1, m2.clone(), hijack, fake_resign];
        let state = reconstruct(&events, &white.public_key()).unwrap();
        assert_eq!(state.white_pubkey, Some(white.public_key()));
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
            private_challenge_tags(&black.public_key(), true),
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
            vec![Tag::event(start.id), Tag::event(m1.id)],
            115,
        );
        // White validly resigns ("0-1" signed by White) using Jester v0 control kind 2.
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
    fn open_challenges_work_for_both_white_and_black_challengers() {
        let black_challenger = Keys::generate();
        let white_joiner = Keys::generate();
        let bystander = Keys::generate();

        // Legacy `player_color: "black"` open public challenge: white_pubkey must be None,
        // and any signed-in viewer (other than challenger) gets WhitePlayer to play ply 1!
        let mut legacy_black_start = JesterContent::new_start(Color::White);
        legacy_black_start.player_color = Some("black".to_string());
        let start_black = sign_jester(
            &black_challenger,
            &legacy_black_start,
            public_open_tags(),
            1_000,
        );
        assert!(is_public_open_challenge(&start_black));

        let pre_join_viewer = reconstruct_for_game(
            std::slice::from_ref(&start_black),
            Some(&start_black.id),
            Some(&white_joiner.public_key()),
        )
        .unwrap();
        assert_eq!(pre_join_viewer.white_pubkey, None);
        assert_eq!(
            pre_join_viewer.black_pubkey,
            Some(black_challenger.public_key())
        );
        assert_eq!(pre_join_viewer.viewer_role, ViewerRole::WhitePlayer);

        let pre_join_anon =
            reconstruct_for_game(std::slice::from_ref(&start_black), Some(&start_black.id), None)
                .unwrap();
        assert_eq!(pre_join_anon.viewer_role, ViewerRole::Spectator);

        // Once White joiner plays ply 1, white_pubkey binds permanently and bystander is Spectator.
        let m1 = sign_jester(
            &white_joiner,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start_black.id)],
            1_010,
        );
        let post_join = reconstruct_for_game(
            &[start_black.clone(), m1.clone()],
            Some(&start_black.id),
            Some(&bystander.public_key()),
        )
        .unwrap();
        assert_eq!(post_join.white_pubkey, Some(white_joiner.public_key()));
        assert_eq!(post_join.black_pubkey, Some(black_challenger.public_key()));
        assert_eq!(post_join.viewer_role, ViewerRole::Spectator);
        assert_eq!(post_join.move_history, vec!["e4"]);

        // White creates an open public challenge: White can play ply 1 with no opponent,
        // and Black joiner gets BlackPlayer to reply on ply 2!
        let start_white = sign_jester(
            &white_joiner,
            &JesterContent::new_start(Color::White),
            public_open_tags(),
            2_000,
        );
        let w_m1 = sign_jester(
            &white_joiner,
            &JesterContent::new_move("", "d4", &[]),
            vec![Tag::event(start_white.id)],
            2_010,
        );
        let black_viewer = reconstruct_for_game(
            &[start_white.clone(), w_m1],
            Some(&start_white.id),
            Some(&black_challenger.public_key()),
        )
        .unwrap();
        assert_eq!(black_viewer.white_pubkey, Some(white_joiner.public_key()));
        assert_eq!(black_viewer.black_pubkey, None);
        assert_eq!(black_viewer.viewer_role, ViewerRole::BlackPlayer);
        assert_eq!(black_viewer.move_history, vec!["d4"]);
    }

    #[test]
    fn private_challenges_preserve_opponent_binding_without_public_sentinel() {
        let challenger = Keys::generate();
        let invitee = Keys::generate();
        let stranger = Keys::generate();

        // Upstream private challenge using only `jester_private_start_ref` (no `p` tag,
        // no public sentinel) with legacy `player_color: "black"`.
        let mut legacy_black = JesterContent::new_start(Color::White);
        legacy_black.player_color = Some("black".to_string());
        let private_start = sign_jester(
            &challenger,
            &legacy_black,
            private_challenge_tags(&invitee.public_key(), false),
            1_000,
        );
        assert!(!is_public_open_challenge(&private_start));
        assert!(is_private_challenge_for(&private_start, &invitee.public_key()));
        assert!(!is_private_challenge_for(&private_start, &stranger.public_key()));

        // Invitee is bound to WhitePlayer; stranger cannot claim the unbound seat.
        let for_invitee = reconstruct_for_game(
            std::slice::from_ref(&private_start),
            Some(&private_start.id),
            Some(&invitee.public_key()),
        )
        .unwrap();
        assert_eq!(for_invitee.white_pubkey, Some(invitee.public_key()));
        assert_eq!(for_invitee.black_pubkey, Some(challenger.public_key()));
        assert_eq!(for_invitee.viewer_role, ViewerRole::WhitePlayer);

        let for_stranger = reconstruct_for_game(
            std::slice::from_ref(&private_start),
            Some(&private_start.id),
            Some(&stranger.public_key()),
        )
        .unwrap();
        assert_eq!(for_stranger.viewer_role, ViewerRole::Spectator);

        // Stranger posts an earlier legal ply-1 move; invitee posts a later legal ply-1 move.
        // From challenger, invitee, and spectator perspectives, stranger MUST be ignored.
        let stranger_m1 = sign_jester(
            &stranger,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(private_start.id), Tag::event(private_start.id)],
            1_010,
        );
        let invitee_m1 = sign_jester(
            &invitee,
            &JesterContent::new_move("", "d4", &[]),
            vec![Tag::event(private_start.id), Tag::event(private_start.id)],
            1_020,
        );
        let events = vec![private_start.clone(), stranger_m1.clone(), invitee_m1.clone()];
        for viewer in [
            Some(challenger.public_key()),
            Some(invitee.public_key()),
            Some(stranger.public_key()),
            None,
        ] {
            let state =
                reconstruct_for_game(&events, Some(&private_start.id), viewer.as_ref()).unwrap();
            assert_eq!(state.white_pubkey, Some(invitee.public_key()));
            assert_eq!(state.black_pubkey, Some(challenger.public_key()));
            assert_eq!(state.move_history, vec!["d4"]);
            assert_eq!(state.head_event_id, invitee_m1.id);
        }

        // Even if challenger plays ply 1 after stranger's forged ply 1, stranger cannot flip
        // challenger_color on a private legacy-black challenge.
        let challenger_m1 = sign_jester(
            &challenger,
            &JesterContent::new_move("", "c4", &[]),
            vec![Tag::event(private_start.id), Tag::event(private_start.id)],
            1_015,
        );
        let state_after_challenger_p1 = reconstruct_for_game(
            &[private_start.clone(), stranger_m1, challenger_m1.clone()],
            Some(&private_start.id),
            Some(&challenger.public_key()),
        )
        .unwrap();
        assert_eq!(
            state_after_challenger_p1.white_pubkey,
            Some(challenger.public_key())
        );
        assert_eq!(state_after_challenger_p1.black_pubkey, None);
        assert_eq!(state_after_challenger_p1.move_history, vec!["c4"]);
    }

    #[test]
    fn private_white_challenge_without_ptag_blocks_third_party_hijack() {
        let challenger = Keys::generate();
        let invitee = Keys::generate();
        let stranger = Keys::generate();
        let spectator = Keys::generate();

        let private_start = sign_jester(
            &challenger,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&invitee.public_key(), false),
            1_000,
        );
        let m1 = sign_jester(
            &challenger,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(private_start.id), Tag::event(private_start.id)],
            1_010,
        );
        // Attacker posts an earlier legal ply-2 move trying to hijack the unbound opponent seat.
        let stranger_m2 = sign_jester(
            &stranger,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(private_start.id), Tag::event(m1.id)],
            1_015,
        );

        // Before invitee replies, stranger's ply-2 move must be ignored for every viewer.
        let pre_invitee = vec![private_start.clone(), m1.clone(), stranger_m2.clone()];
        for (viewer, expected_black) in [
            (Some(challenger.public_key()), None),
            (Some(invitee.public_key()), Some(invitee.public_key())),
            (Some(spectator.public_key()), None),
            (None, None),
        ] {
            let state =
                reconstruct_for_game(&pre_invitee, Some(&private_start.id), viewer.as_ref())
                    .unwrap();
            assert_eq!(state.white_pubkey, Some(challenger.public_key()));
            assert_eq!(state.black_pubkey, expected_black);
            assert_eq!(state.move_history, vec!["e4"]);
            assert_eq!(state.head_event_id, m1.id);
        }

        // Invitee replies later with c5: all viewers bind strictly to invitee and replay ["e4", "c5"].
        let invitee_m2 = sign_jester(
            &invitee,
            &JesterContent::new_move("", "c5", &["e4".into()]),
            vec![Tag::event(private_start.id), Tag::event(m1.id)],
            1_020,
        );
        let full = vec![private_start.clone(), m1, stranger_m2, invitee_m2.clone()];
        for viewer in [
            Some(challenger.public_key()),
            Some(invitee.public_key()),
            Some(spectator.public_key()),
            None,
        ] {
            let state =
                reconstruct_for_game(&full, Some(&private_start.id), viewer.as_ref()).unwrap();
            assert_eq!(state.white_pubkey, Some(challenger.public_key()));
            assert_eq!(state.black_pubkey, Some(invitee.public_key()));
            assert_eq!(state.move_history, vec!["e4", "c5"]);
            assert_eq!(state.head_event_id, invitee_m2.id);
        }
    }

    #[test]
    fn ply1_accepts_both_dual_and_legacy_single_start_etags() {
        let white = Keys::generate();
        let black = Keys::generate();
        let unrelated = EventId::from_byte_array([7u8; 32]);

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
            1_000,
        );

        // Spurious unrelated second e-tag and triple e-tag must still be rejected on ply 1.
        let bad_unrelated = sign_jester(
            &white,
            &JesterContent::new_move("", "d4", &[]),
            vec![Tag::event(start.id), Tag::event(unrelated)],
            1_005,
        );
        let bad_triple = sign_jester(
            &white,
            &JesterContent::new_move("", "c4", &[]),
            vec![
                Tag::event(start.id),
                Tag::event(start.id),
                Tag::event(start.id),
            ],
            1_006,
        );

        // Canonical Jester v0 ply 1: `[start.id, start.id]`.
        let dual_m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id), Tag::event(start.id)],
            1_010,
        );
        let m2_from_dual = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(dual_m1.id)],
            1_020,
        );
        let dual_state = reconstruct_for_game(
            &[
                start.clone(),
                bad_unrelated.clone(),
                bad_triple.clone(),
                dual_m1.clone(),
                m2_from_dual.clone(),
            ],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert_eq!(dual_state.move_history, vec!["e4", "e5"]);
        assert_eq!(dual_state.head_event_id, m2_from_dual.id);

        // Legacy single-tag ply 1: `[start.id]`.
        let legacy_m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "Nf3", &[]),
            vec![Tag::event(start.id)],
            1_010,
        );
        let legacy_state = reconstruct_for_game(
            &[start.clone(), bad_unrelated, bad_triple, legacy_m1.clone()],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert_eq!(legacy_state.move_history, vec!["Nf3"]);
        assert_eq!(legacy_state.head_event_id, legacy_m1.id);
    }

    #[test]
    fn prevents_forged_abandonment_from_backdating_unilateral_play_or_stale_history() {
        let white = Keys::generate();
        let black = Keys::generate();
        let other_game = EventId::from_byte_array([0u8; 32]);

        // 1. Unilateral White `start` + `m1` where Black never participated MUST NOT allow abandonment.
        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
            1_000,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id)],
            1_100,
        );
        let unilateral_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into()], "1-0", "abandonment"),
            vec![Tag::event(start.id)],
            1_100 + ABANDONMENT_CLAIM_SECS,
        );
        let state_unilateral = reconstruct_for_game(
            &[start.clone(), m1.clone(), unilateral_abandon],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert!(!state_unilateral.is_game_over);
        assert!(!state_unilateral.opponent_has_participated);

        // 2. Black participates on ply 2; White attempts a BACKDATED ply 3 earlier than m2.
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            5_000,
        );
        let backdated_m3 = sign_jester(
            &white,
            &JesterContent::new_move("", "Nf3", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(m2.id)],
            4_999, // earlier than m2 (5_000)!
        );
        let forged_after_backdate = sign_jester(
            &white,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into(), "Nf3".into()],
                "1-0",
                "abandonment",
            ),
            vec![Tag::event(start.id)],
            4_999 + ABANDONMENT_CLAIM_SECS,
        );
        let state_backdated = reconstruct_for_game(
            &[start.clone(), m1.clone(), m2.clone(), backdated_m3, forged_after_backdate],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert_eq!(state_backdated.move_history, vec!["e4", "e5"]);
        assert!(!state_backdated.is_game_over);

        // 3. Valid ply 3 by White; test stale history, wrong start e-tag, live-observed
        //    independent anchor, future-dated claim, and finally legitimate abandonment.
        let m3 = sign_jester(
            &white,
            &JesterContent::new_move("", "Nf3", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(m2.id)],
            5_100,
        );
        // Stale history (`["e4"]` instead of `["e4", "e5", "Nf3"]`) is rejected.
        let stale_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal("", &["e4".into()], "1-0", "abandonment"),
            vec![Tag::event(start.id)],
            5_100 + ABANDONMENT_CLAIM_SECS,
        );
        // Missing/wrong start_event.id `e`-tag is rejected.
        let wrong_etag_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into(), "Nf3".into()],
                "1-0",
                "abandonment",
            ),
            vec![Tag::event(other_game)],
            5_100 + ABANDONMENT_CLAIM_SECS,
        );
        let state_rejected = reconstruct_for_game(
            &[
                start.clone(),
                m1.clone(),
                m2.clone(),
                m3.clone(),
                stale_abandon,
                wrong_etag_abandon,
            ],
            Some(&start.id),
            Some(&white.public_key()),
        )
        .unwrap();
        assert!(!state_rejected.is_game_over);

        let valid_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into(), "Nf3".into()],
                "1-0",
                "abandonment",
            ),
            vec![Tag::event(start.id)],
            5_100 + ABANDONMENT_CLAIM_SECS,
        );

        // If m3 was observed live much later (attacker backdated m3 to 5_100 at wall-clock 5_100+3d),
        // the independent observation anchor blocks instant abandonment!
        let mut observed = HashMap::new();
        observed.insert(m3.id, 5_100 + ABANDONMENT_CLAIM_SECS);
        let state_observed_block = reconstruct_for_game_at(
            &[
                start.clone(),
                m1.clone(),
                m2.clone(),
                m3.clone(),
                valid_abandon.clone(),
            ],
            Some(&start.id),
            Some(&white.public_key()),
            Some(5_100 + ABANDONMENT_CLAIM_SECS),
            Some(&observed),
        )
        .unwrap();
        assert!(!state_observed_block.is_game_over);

        // Future-dated abandonment claim relative to wall clock `now = 6_000` is rejected.
        let state_future_block = reconstruct_for_game_at(
            &[
                start.clone(),
                m1.clone(),
                m2.clone(),
                m3.clone(),
                valid_abandon.clone(),
            ],
            Some(&start.id),
            Some(&white.public_key()),
            Some(6_000),
            None,
        )
        .unwrap();
        assert!(!state_future_block.is_game_over);

        // Legitimate abandonment after 3 days settles 1-0!
        let state_valid = reconstruct_for_game_at(
            &[start, m1, m2, m3, valid_abandon],
            Some(&state_rejected.start_event_id),
            Some(&white.public_key()),
            Some(5_100 + ABANDONMENT_CLAIM_SECS),
            None,
        )
        .unwrap();
        assert!(state_valid.is_game_over);
        assert_eq!(state_valid.result.as_deref(), Some("1-0"));
        assert_eq!(state_valid.termination.as_deref(), Some("abandonment"));
    }

    #[test]
    fn enforces_etag_linkage_move_history_match_and_draw_agreement_binding() {
        let white = Keys::generate();
        let black = Keys::generate();
        let attacker = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
            1_000,
        );
        // Ply 1 with mismatched `content.move` ("d4" vs history ["e4"]) must be rejected.
        let mut bad_mv_content = JesterContent::new_move("", "e4", &[]);
        bad_mv_content.mv = Some("d4".to_string());
        let bad_mv = sign_jester(&white, &bad_mv_content, vec![Tag::event(start.id)], 1_050);

        // Ply 1 with extra spurious unrelated second e-tag must be rejected.
        let spurious_id = EventId::from_byte_array([9u8; 32]);
        let bad_etag_ply1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id), Tag::event(spurious_id)],
            1_060,
        );

        // Valid ply 1 with UCI `content.move = "e2e4"` matching SAN `"e4"` is accepted!
        let mut uci_m1_content = JesterContent::new_move("", "e4", &[]);
        uci_m1_content.mv = Some("e2e4".to_string());
        let m1 = sign_jester(&white, &uci_m1_content, vec![Tag::event(start.id)], 1_100);

        // Ply 2 missing the `prev_move_id` e-tag (only `[start.id]`) must be rejected.
        let unlinked_m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id)],
            1_150,
        );

        // Valid ply 2 with `[start.id, m1.id]` is accepted.
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            1_200,
        );

        // Forged draw offer from third party is ignored.
        let forged_offer = sign_jester(
            &attacker,
            &JesterContent::new_draw_offer("", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id)],
            1_250,
        );

        // Valid draw offer from White at ply 2 (`kind: 2`, t=1_300).
        let white_offer = sign_jester(
            &white,
            &JesterContent::new_draw_offer("", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id)],
            1_300,
        );

        // Draw agreement with WRONG ply history (`["e4"]`) must be rejected.
        let wrong_ply_accept = sign_jester(
            &black,
            &JesterContent::new_terminal("", &["e4".into()], "1/2-1/2", "draw_agreement"),
            vec![Tag::event(start.id)],
            1_350,
        );
        // Draw agreement with backdated timestamp BEFORE the offer (`1_299 < 1_300`) must be rejected.
        let backdated_accept = sign_jester(
            &black,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into()],
                "1/2-1/2",
                "draw_agreement",
            ),
            vec![Tag::event(start.id)],
            1_299,
        );

        let mid_state = reconstruct_for_game(
            &[
                start.clone(),
                bad_mv,
                bad_etag_ply1,
                m1.clone(),
                unlinked_m2,
                m2.clone(),
                forged_offer,
                white_offer.clone(),
                wrong_ply_accept,
                backdated_accept,
            ],
            Some(&start.id),
            Some(&black.public_key()),
        )
        .unwrap();
        assert_eq!(mid_state.move_history, vec!["e4", "e5"]);
        assert_eq!(mid_state.head_event_id, m2.id);
        assert_eq!(mid_state.draw_offered_by, Some(white.public_key()));
        assert!(!mid_state.is_game_over);

        // Valid draw agreement at matching ply & timestamp >= offer_ts settles 1/2-1/2!
        let valid_accept = sign_jester(
            &black,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into()],
                "1/2-1/2",
                "draw_agreement",
            ),
            vec![Tag::event(start.id)],
            1_350,
        );
        let final_state = reconstruct_for_game(
            &[start.clone(), m1, m2, white_offer, valid_accept],
            Some(&start.id),
            Some(&black.public_key()),
        )
        .unwrap();
        assert!(final_state.is_game_over);
        assert_eq!(final_state.result.as_deref(), Some("1/2-1/2"));
        assert_eq!(final_state.termination.as_deref(), Some("draw_agreement"));
    }

    #[test]
    fn legacy_black_start_recovers_when_creator_moves_first_per_jester_v0() {
        let creator = Keys::generate();
        let opponent = Keys::generate();

        let mut legacy_black = JesterContent::new_start(Color::White);
        legacy_black.player_color = Some("black".to_string());
        let start = sign_jester(
            &creator,
            &legacy_black,
            private_challenge_tags(&opponent.public_key(), true),
            1_000,
        );
        // Creator moves first as White per upstream Jester v0 semantics.
        let m1 = sign_jester(
            &creator,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id)],
            1_010,
        );
        let m2 = sign_jester(
            &opponent,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            1_020,
        );

        let state = reconstruct_for_game(
            &[start.clone(), m1.clone(), m2.clone()],
            Some(&start.id),
            Some(&creator.public_key()),
        )
        .unwrap();
        assert_eq!(state.white_pubkey, Some(creator.public_key()));
        assert_eq!(state.black_pubkey, Some(opponent.public_key()));
        assert_eq!(state.viewer_role, ViewerRole::WhitePlayer);
        assert_eq!(state.move_history, vec!["e4", "e5"]);

        let protected = protected_game_event_ids(
            &[start.clone(), m1.clone(), m2.clone()],
            Some(&start.id),
            Some(&creator.public_key()),
        );
        assert!(protected.contains(&start.id));
        assert!(protected.contains(&m1.id));
        assert!(protected.contains(&m2.id));
    }

    #[test]
    fn backdated_earlier_ply_fork_cannot_erase_checkmate_chain() {
        let white = Keys::generate();
        let black = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
            1_000,
        );
        // Fool's mate: 1. f3 e5 2. g4 Qh4#
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "f3", &[]),
            vec![Tag::event(start.id), Tag::event(start.id)],
            1_010,
        );
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["f3".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            1_020,
        );
        let m3 = sign_jester(
            &white,
            &JesterContent::new_move("", "g4", &["f3".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(m2.id)],
            1_030,
        );
        let m4_mate = sign_jester(
            &black,
            &JesterContent::new_move("", "Qh4#", &["f3".into(), "e5".into(), "g4".into()]),
            vec![Tag::event(start.id), Tag::event(m3.id)],
            1_040,
        );

        // Losing White publishes a backdated alternate ply-1 move (`e4` at t=1_000 == start.ts)
        // AND an alternate backdated ply-3 move (`e3` at t=1_020 == m2.ts) to try to erase checkmate.
        let backdated_p1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id), Tag::event(start.id)],
            1_000,
        );
        let backdated_p3 = sign_jester(
            &white,
            &JesterContent::new_move("", "e3", &["f3".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(m2.id)],
            1_020,
        );

        let state = reconstruct_for_game(
            &[start, m1, m2, m3, m4_mate.clone(), backdated_p1, backdated_p3],
            None,
            Some(&black.public_key()),
        )
        .unwrap();
        assert_eq!(state.move_history, vec!["f3", "e5", "g4", "Qh4#"]);
        assert_eq!(state.head_event_id, m4_mate.id);
        assert!(state.is_game_over);
        assert_eq!(state.result.as_deref(), Some("0-1"));
        assert_eq!(state.termination.as_deref(), Some("checkmate"));
    }

    #[test]
    fn backdated_ply2_cannot_hijack_confirmed_open_challenge_seat() {
        let challenger = Keys::generate();
        let alice = Keys::generate();
        let attacker = Keys::generate();

        let start = sign_jester(
            &challenger,
            &JesterContent::new_start(Color::White),
            public_open_tags(),
            1_000,
        );
        let m1 = sign_jester(
            &challenger,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id), Tag::event(start.id)],
            1_010,
        );
        // Alice legitimately joins on ply 2 at t=1_020 and White confirms her seat by replying at ply 3.
        let alice_m2 = sign_jester(
            &alice,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            1_020,
        );
        let white_m3 = sign_jester(
            &challenger,
            &JesterContent::new_move("", "Nf3", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(alice_m2.id)],
            1_030,
        );
        // Attacker publishes a backdated legal ply-2 move at t=1_010 (earlier than Alice's t=1_020).
        let hijack_m2 = sign_jester(
            &attacker,
            &JesterContent::new_move("", "c5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            1_010,
        );

        let state = reconstruct_for_game(
            &[start.clone(), m1, alice_m2, white_m3.clone(), hijack_m2],
            Some(&start.id),
            Some(&challenger.public_key()),
        )
        .unwrap();
        assert_eq!(state.white_pubkey, Some(challenger.public_key()));
        assert_eq!(state.black_pubkey, Some(alice.public_key()));
        assert_eq!(state.move_history, vec!["e4", "e5", "Nf3"]);
        assert_eq!(state.head_event_id, white_m3.id);
    }

    #[test]
    fn later_draw_offer_or_move_cannot_void_agreed_draw() {
        let white = Keys::generate();
        let black = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
            1_000,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id), Tag::event(start.id)],
            1_010,
        );
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            1_020,
        );
        let white_offer = sign_jester(
            &white,
            &JesterContent::new_draw_offer("", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id)],
            1_030,
        );
        let black_accept = sign_jester(
            &black,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into()],
                "1/2-1/2",
                "draw_agreement",
            ),
            vec![Tag::event(start.id)],
            1_040,
        );
        // Attacker (White) tries to void the finished draw by publishing a newer draw offer
        // AND playing ply 3 after the mutual agreement.
        let voiding_offer = sign_jester(
            &white,
            &JesterContent::new_draw_offer("", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id)],
            1_050,
        );
        let post_draw_move = sign_jester(
            &white,
            &JesterContent::new_move("", "Nf3", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(m2.id)],
            1_060,
        );

        let state = reconstruct_for_game(
            &[
                start.clone(),
                m1,
                m2.clone(),
                white_offer,
                black_accept,
                voiding_offer,
                post_draw_move,
            ],
            Some(&start.id),
            Some(&black.public_key()),
        )
        .unwrap();
        assert!(state.is_game_over);
        assert_eq!(state.result.as_deref(), Some("1/2-1/2"));
        assert_eq!(state.termination.as_deref(), Some("draw_agreement"));
        assert_eq!(state.move_history, vec!["e4", "e5"]);
        assert_eq!(state.head_event_id, m2.id);
    }

    #[test]
    fn abandonment_ignores_control_stalling_blocks_post_claim_moves_and_fails_closed_without_clock() {
        let white = Keys::generate();
        let black = Keys::generate();

        let start = sign_jester(
            &white,
            &JesterContent::new_start(Color::White),
            private_challenge_tags(&black.public_key(), true),
            1_000,
        );
        let m1 = sign_jester(
            &white,
            &JesterContent::new_move("", "e4", &[]),
            vec![Tag::event(start.id), Tag::event(start.id)],
            1_100,
        );
        let m2 = sign_jester(
            &black,
            &JesterContent::new_move("", "e5", &["e4".into()]),
            vec![Tag::event(start.id), Tag::event(m1.id)],
            5_000,
        );
        let m3 = sign_jester(
            &white,
            &JesterContent::new_move("", "Nf3", &["e4".into(), "e5".into()]),
            vec![Tag::event(start.id), Tag::event(m2.id)],
            5_100,
        );

        let claim_ts = 5_100 + ABANDONMENT_CLAIM_SECS;
        // Stalling Black emits a far-future `kind:2` control/draw-offer event trying to push
        // `abandonment_anchor_at` into the future forever.
        let future_stall_control = sign_jester(
            &black,
            &JesterContent::new_draw_offer("", &["e4".into(), "e5".into(), "Nf3".into()]),
            vec![Tag::event(start.id)],
            claim_ts + 10 * ABANDONMENT_CLAIM_SECS,
        );
        let valid_abandon = sign_jester(
            &white,
            &JesterContent::new_terminal(
                "",
                &["e4".into(), "e5".into(), "Nf3".into()],
                "1-0",
                "abandonment",
            ),
            vec![Tag::event(start.id)],
            claim_ts,
        );
        // Black also tries to play a late ply 4 AFTER the valid abandonment claim.
        let late_m4 = sign_jester(
            &black,
            &JesterContent::new_move("", "Nc6", &["e4".into(), "e5".into(), "Nf3".into()]),
            vec![Tag::event(start.id), Tag::event(m3.id)],
            claim_ts + 60,
        );

        let all = vec![
            start.clone(),
            m1,
            m2,
            m3.clone(),
            future_stall_control,
            valid_abandon,
            late_m4,
        ];

        // With `now_secs: None`, abandonment MUST fail closed!
        let no_clock = reconstruct_for_game(&all, Some(&start.id), Some(&white.public_key())).unwrap();
        assert!(
            no_clock.termination.as_deref() != Some("abandonment"),
            "abandonment must fail closed when now_secs is None"
        );

        // With wall clock at `claim_ts + 120`, future `kind:2` stalling is ignored and late ply 4 is rejected!
        let with_clock = reconstruct_for_game_at(
            &all,
            Some(&start.id),
            Some(&white.public_key()),
            Some(claim_ts + 120),
            None,
        )
        .unwrap();
        assert!(with_clock.is_game_over);
        assert_eq!(with_clock.result.as_deref(), Some("1-0"));
        assert_eq!(with_clock.termination.as_deref(), Some("abandonment"));
        assert_eq!(with_clock.move_history, vec!["e4", "e5", "Nf3"]);
        assert_eq!(with_clock.abandonment_anchor_at, 5_100);
    }
}
