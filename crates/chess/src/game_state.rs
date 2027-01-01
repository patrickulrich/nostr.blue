use rschess::{Board, Move, Color, Piece, PieceType, GameResult};

#[derive(Debug, Clone)]
pub struct HistoryStep {
    pub board: Board,
    #[allow(dead_code)]
    pub san_move: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BoardSnapshot {
    board: Board,
    history: Vec<HistoryStep>,
    pointer: usize,
    san_list: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GameState {
    board: Board,
    history: Vec<HistoryStep>,
    pointer: usize,
    san_list: Vec<String>,
}

impl GameState {
    pub fn new_game() -> Self {
        Self::from_fen(None).expect("default FEN is valid")
    }

    pub fn from_fen(fen: Option<&str>) -> Result<Self, String> {
        let board = match fen {
            Some(f) => Self::parse_fen_board(f)?,
            None => Board::default(),
        };
        let board_clone = board.clone();
        Ok(Self {
            board,
            history: vec![HistoryStep {
                board: board_clone,
                san_move: None,
            }],
            pointer: 0,
            san_list: vec![],
        })
    }

    /// Safely parse a FEN string into a `Board` without triggering `rschess` panics
    /// on non-ASCII inputs, missing kings, or crafted en-passant targets that would
    /// allow erasing an enemy king or non-pawn piece.
    fn parse_fen_board(raw: &str) -> Result<Board, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.is_ascii() {
            return Err("Invalid FEN: must be non-empty ASCII".to_string());
        }
        Self::validate_fen_board_invariants(trimmed)?;
        let parsed = rschess::Fen::try_from(trimmed)
            .map_err(|e| format!("Invalid FEN: {:?}", e))?;
        let board = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Board::from_fen(parsed)
        }))
        .map_err(|_| "Invalid FEN: chess engine rejected board state".to_string())?;
        Ok(board)
    }

    /// Pre-validate structural FEN invariants that `rschess 2.0.5` does not check:
    /// - Exactly 8 ranks of 8 squares each, with exactly one white king (`K`) and one black king (`k`).
    /// - Valid side to move (`w` or `b`).
    /// - When field 4 (en-passant target) is not `"-"`, verify rank parity (`6` for white to move,
    ///   `3` for black to move), empty target square, empty two-square origin square, and an enemy
    ///   pawn on the captured square.
    fn validate_fen_board_invariants(trimmed: &str) -> Result<(), String> {
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() < 4 {
            return Err("Invalid FEN: expected at least 4 fields".to_string());
        }
        let placement = fields[0];
        let side = fields[1];
        let ep = fields[3];

        if side != "w" && side != "b" {
            return Err("Invalid FEN: side to move must be 'w' or 'b'".to_string());
        }

        // board[rank_idx][file_idx], where rank_idx 0 = rank '8', rank_idx 7 = rank '1'.
        let mut grid = [[None::<char>; 8]; 8];
        let mut white_kings = 0usize;
        let mut black_kings = 0usize;
        let ranks: Vec<&str> = placement.split('/').collect();
        if ranks.len() != 8 {
            return Err("Invalid FEN: piece placement must have 8 ranks".to_string());
        }
        for (rank_idx, rank_str) in ranks.iter().enumerate() {
            let mut file_idx = 0usize;
            for ch in rank_str.chars() {
                if let Some(skip) = ch.to_digit(10) {
                    if skip == 0 || skip > 8 {
                        return Err("Invalid FEN: invalid empty-square digit".to_string());
                    }
                    file_idx += skip as usize;
                    if file_idx > 8 {
                        return Err("Invalid FEN: rank exceeds 8 files".to_string());
                    }
                } else if matches!(
                    ch,
                    'P' | 'N' | 'B' | 'R' | 'Q' | 'K' | 'p' | 'n' | 'b' | 'r' | 'q' | 'k'
                ) {
                    if file_idx >= 8 {
                        return Err("Invalid FEN: rank exceeds 8 files".to_string());
                    }
                    if ch == 'K' {
                        white_kings += 1;
                    } else if ch == 'k' {
                        black_kings += 1;
                    }
                    grid[rank_idx][file_idx] = Some(ch);
                    file_idx += 1;
                } else {
                    return Err(format!("Invalid FEN: unrecognized piece '{ch}'"));
                }
            }
            if file_idx != 8 {
                return Err("Invalid FEN: rank must span exactly 8 files".to_string());
            }
        }
        if white_kings != 1 || black_kings != 1 {
            return Err("Invalid FEN: board must contain exactly one king per side".to_string());
        }

        if ep != "-" {
            let bytes = ep.as_bytes();
            if bytes.len() != 2 || !(b'a'..=b'h').contains(&bytes[0]) {
                return Err("Invalid FEN: malformed en-passant square".to_string());
            }
            let file_idx = (bytes[0] - b'a') as usize;
            let ep_rank = bytes[1];
            match (side, ep_rank) {
                ("w", b'6') => {
                    // Rank 6 = idx 2 (target), Rank 7 = idx 1 (origin), Rank 5 = idx 3 (captured black pawn).
                    if grid[2][file_idx].is_some()
                        || grid[1][file_idx].is_some()
                        || grid[3][file_idx] != Some('p')
                    {
                        return Err(
                            "Invalid FEN: en-passant target does not match a double-pushed black pawn"
                                .to_string(),
                        );
                    }
                }
                ("b", b'3') => {
                    // Rank 3 = idx 5 (target), Rank 2 = idx 6 (origin), Rank 4 = idx 4 (captured white pawn).
                    if grid[5][file_idx].is_some()
                        || grid[6][file_idx].is_some()
                        || grid[4][file_idx] != Some('P')
                    {
                        return Err(
                            "Invalid FEN: en-passant target does not match a double-pushed white pawn"
                                .to_string(),
                        );
                    }
                }
                _ => {
                    return Err(
                        "Invalid FEN: en-passant rank does not match side to move".to_string(),
                    );
                }
            }
        }

        Ok(())
    }

    pub fn from_pgn(pgn_text: &str) -> Result<(Self, Vec<(String, String)>), String> {
        const MAX_PGN_BYTES: usize = 256 * 1024;
        const MAX_PGN_PLIES: usize = 1_000;
        if pgn_text.len() > MAX_PGN_BYTES {
            return Err("Invalid PGN: input exceeds maximum allowed size".to_string());
        }
        let text = pgn_text.strip_prefix('\u{feff}').unwrap_or(pgn_text).trim();
        if text.is_empty() {
            return Err("Invalid PGN: empty input".to_string());
        }

        let (tags, movetext_rest) = parse_pgn_headers(text);

        // Honor [FEN "..."] unless [SetUp "0"] explicitly disables custom setup.
        let setup_disabled = tags
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("SetUp") && v.trim() == "0");
        let start_board = if !setup_disabled {
            if let Some((_, fen_val)) = tags
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("FEN"))
            {
                Self::parse_fen_board(fen_val)?
            } else {
                Board::default()
            }
        } else {
            Board::default()
        };

        let (tokens, saw_termination) = tokenize_pgn_movetext(movetext_rest);
        if tokens.len() > MAX_PGN_PLIES {
            return Err(format!(
                "Invalid PGN: exceeds maximum supported move count ({MAX_PGN_PLIES} plies)"
            ));
        }

        if tags.is_empty() && tokens.is_empty() && !saw_termination {
            return Err("Invalid PGN: no headers or moves found".to_string());
        }

        let mut gs_board = start_board;
        let mut history: Vec<HistoryStep> = vec![HistoryStep {
            board: gs_board.clone(),
            san_move: None,
        }];
        let mut san_list_valid = Vec::with_capacity(tokens.len());

        for raw_san in tokens {
            let normalized = normalize_san_token(&raw_san);
            if normalized.is_empty() {
                continue;
            }
            let move_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                gs_board.make_move_san(&normalized)
            }))
            .map_err(|_| format!("Invalid PGN move '{raw_san}': chess engine error"))?;
            if let Err(e) = move_res {
                return Err(format!("Invalid PGN move '{}': {:?}", raw_san, e));
            }
            history.push(HistoryStep {
                board: gs_board.clone(),
                san_move: Some(normalized.clone()),
            });
            san_list_valid.push(normalized);
        }

        let pointer = history.len().saturating_sub(1);
        Ok((
            Self {
                board: gs_board,
                history,
                pointer,
                san_list: san_list_valid,
            },
            tags,
        ))
    }

    pub fn make_move_san(&mut self, san: &str) -> Result<(), String> {
        let mut next_board = self.board.clone();
        let m = next_board
            .san_to_move(san)
            .map_err(|e| format!("Invalid SAN: {:?}", e))?;
        next_board
            .make_move(m)
            .map_err(|e| format!("Illegal move: {:?}", e))?;
        self.board = next_board;
        self.history.push(HistoryStep {
            board: self.board.clone(),
            san_move: Some(san.to_string()),
        });
        self.san_list.push(san.to_string());
        self.pointer = self.history.len() - 1;
        Ok(())
    }

    pub fn current_board(&self) -> &Board {
        &self.history[self.pointer].board
    }

    /// The live head board position (independent of the user's history-review `pointer`).
    pub fn head_board(&self) -> &Board {
        &self.board
    }

    /// True when the user has stepped back to inspect a past position rather than the live head.
    pub fn is_viewing_history(&self) -> bool {
        self.pointer < self.total_moves()
    }

    /// Move the history-review pointer to `pointer` (clamped to `0..=total_moves()`).
    pub fn set_pointer(&mut self, pointer: usize) {
        self.pointer = pointer.min(self.total_moves());
    }

    pub fn head_side_to_move(&self) -> Color {
        self.board.side_to_move()
    }

    pub fn head_game_result(&self) -> Option<GameResult> {
        self.board.game_result()
    }

    pub fn head_is_game_over(&self) -> bool {
        self.board.is_game_over()
    }

    pub fn head_is_checkmate(&self) -> bool {
        self.board.is_checkmate()
    }

    pub fn head_is_stalemate(&self) -> bool {
        self.board.is_stalemate()
    }

    pub fn head_fen(&self) -> String {
        format!("{}", self.board.to_fen())
    }

    pub fn head_movetext(&self) -> String {
        self.board.gen_movetext()
    }

    pub fn step_back(&mut self) -> bool {
        if self.pointer > 0 {
            self.pointer -= 1;
            true
        } else {
            false
        }
    }

    pub fn step_forward(&mut self) -> bool {
        if self.pointer < self.history.len() - 1 {
            self.pointer += 1;
            true
        } else {
            false
        }
    }

    pub fn go_to_start(&mut self) {
        self.pointer = 0;
    }

    pub fn go_to_end(&mut self) {
        self.pointer = self.history.len() - 1;
    }

    pub fn pointer(&self) -> usize {
        self.pointer
    }

    pub fn total_moves(&self) -> usize {
        self.history.len().saturating_sub(1)
    }

    pub fn side_to_move(&self) -> Color {
        self.current_board().side_to_move()
    }

    pub fn legal_moves_from(&self, file: char, rank: char) -> Vec<Move> {
        if rschess::sq_to_idx(file, rank).is_err() {
            return vec![];
        }
        self.current_board()
            .gen_legal_moves()
            .into_iter()
            .filter(|m| m.from_square() == (file, rank))
            .collect()
    }

    pub fn get_legal_move(&self, from_file: char, from_rank: char, to_file: char, to_rank: char) -> Option<Move> {
        let board = self.current_board();
        board
            .gen_legal_moves()
            .into_iter()
            .find(|m| {
                let (ff, fr) = m.from_square();
                let (tf, tr) = m.to_square();
                ff == from_file && fr == from_rank && tf == to_file && tr == to_rank
            })
    }

    pub fn get_legal_promotion_move(
        &self,
        from_file: char,
        from_rank: char,
        to_file: char,
        to_rank: char,
        promo_char: char,
    ) -> Option<Move> {
        let board = self.current_board();
        let target = promo_char.to_ascii_uppercase();
        board.gen_legal_moves().into_iter().find(|m| {
            let (ff, fr) = m.from_square();
            let (tf, tr) = m.to_square();
            if ff != from_file || fr != from_rank || tf != to_file || tr != to_rank {
                return false;
            }
            matches!(
                m.special_move_type(),
                Some(rschess::SpecialMoveType::Promotion(pt)) if char::from(pt) == target
            )
        })
    }

    pub fn occupant(&self, file: char, rank: char) -> Option<Piece> {
        self.current_board()
            .occupant_of_square(file, rank)
            .ok()
            .flatten()
    }

    /// Current UTC Unix timestamp in seconds using `nostr::types::Timestamp`
    /// (backed by `universal_time`, safe on both native and `wasm32`).
    fn utc_now_secs() -> u64 {
        nostr::types::Timestamp::now().as_secs()
    }

    /// Format a Unix timestamp (seconds) as a PGN UTC `Date` tag (`YYYY.MM.DD`),
    /// falling back to PGN's standard unknown-date marker `"????.??.??"`.
    fn pgn_utc_date(now_secs: u64) -> String {
        i64::try_from(now_secs)
            .ok()
            .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
            .map(|dt| dt.format("%Y.%m.%d").to_string())
            .unwrap_or_else(|| "????.??.??".to_string())
    }

    pub fn to_pgn(&self, extra_tags: Vec<(String, String)>) -> Result<String, String> {
        self.to_pgn_at(Self::utc_now_secs(), extra_tags)
    }

    pub fn to_pgn_at(
        &self,
        now_secs: u64,
        extra_tags: Vec<(String, String)>,
    ) -> Result<String, String> {
        let mut board = self
            .history
            .first()
            .map(|h| h.board.clone())
            .unwrap_or_default();
        for san in &self.san_list {
            board
                .make_move_san(san)
                .map_err(|e| format!("Failed to replay move {}: {:?}", san, e))?;
        }
        let result_tag = board
            .game_result()
            .map(|r| format!("{}", r))
            .unwrap_or_else(|| "*".to_string());
        let mut event_val = "Live Chess Game".to_string();
        let mut site_val = "Nostr".to_string();
        let mut date_val = Self::pgn_utc_date(now_secs);
        let mut round_val = "?".to_string();
        let mut white_val = "?".to_string();
        let mut black_val = "?".to_string();
        let mut result_val = result_tag;
        let mut supplemental_tags = std::collections::BTreeMap::new();
        for (k, v) in extra_tags {
            if k.eq_ignore_ascii_case("Event") {
                event_val = v;
            } else if k.eq_ignore_ascii_case("Site") {
                site_val = v;
            } else if k.eq_ignore_ascii_case("Date") {
                date_val = v;
            } else if k.eq_ignore_ascii_case("Round") {
                round_val = v;
            } else if k.eq_ignore_ascii_case("White") {
                white_val = v;
            } else if k.eq_ignore_ascii_case("Black") {
                black_val = v;
            } else if k.eq_ignore_ascii_case("Result") {
                result_val = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("SetUp") || k.eq_ignore_ascii_case("FEN") {
                // `SetUp` and `FEN` are emitted authoritatively from the board's starting position.
            } else {
                if !is_valid_pgn_tag_name(&k) {
                    return Err(format!("Invalid PGN tag name: '{k}'"));
                }
                supplemental_tags.insert(k, v);
            }
        }
        if !is_valid_pgn_result(&result_val) {
            return Err(format!(
                "Invalid PGN Result '{}': expected 1-0, 0-1, 1/2-1/2, or *",
                result_val
            ));
        }

        let mut pgn = String::new();
        for (name, val) in [
            ("Event", event_val.as_str()),
            ("Site", site_val.as_str()),
            ("Date", date_val.as_str()),
            ("Round", round_val.as_str()),
            ("White", white_val.as_str()),
            ("Black", black_val.as_str()),
            ("Result", result_val.as_str()),
        ] {
            pgn.push('[');
            pgn.push_str(name);
            pgn.push_str(" \"");
            pgn.push_str(&escape_pgn_tag_value(val));
            pgn.push_str("\"]\n");
        }

        let initial_fen = board.initial_fen().to_string();
        if initial_fen != STANDARD_START_FEN {
            pgn.push_str("[SetUp \"1\"]\n");
            pgn.push_str("[FEN \"");
            pgn.push_str(&escape_pgn_tag_value(&initial_fen));
            pgn.push_str("\"]\n");
        }

        for (name, val) in supplemental_tags {
            pgn.push('[');
            pgn.push_str(&name);
            pgn.push_str(" \"");
            pgn.push_str(&escape_pgn_tag_value(&val));
            pgn.push_str("\"]\n");
        }

        pgn.push('\n');
        let movetext = board.gen_movetext();
        if !movetext.is_empty() {
            pgn.push_str(&movetext);
            pgn.push(' ');
        }
        pgn.push_str(&result_val);
        Ok(pgn)
    }

    pub fn game_result(&self) -> Option<GameResult> {
        self.current_board().game_result()
    }

    pub fn is_game_over(&self) -> bool {
        self.current_board().is_game_over()
    }

    pub fn is_check(&self) -> bool {
        self.current_board().is_check()
    }

    pub fn is_checkmate(&self) -> bool {
        self.current_board().is_checkmate()
    }

    pub fn is_stalemate(&self) -> bool {
        self.current_board().is_stalemate()
    }

    pub fn fen(&self) -> String {
        format!("{}", self.current_board().to_fen())
    }

    pub fn san_list(&self) -> &[String] {
        &self.san_list
    }

    pub fn movetext(&self) -> String {
        self.current_board().gen_movetext()
    }

    pub fn snapshot(&self) -> BoardSnapshot {
        BoardSnapshot {
            board: self.board.clone(),
            history: self.history.clone(),
            pointer: self.pointer,
            san_list: self.san_list.clone(),
        }
    }

    pub fn restore_snapshot(&mut self, snap: BoardSnapshot) {
        self.board = snap.board;
        self.history = snap.history;
        self.pointer = snap.pointer;
        self.san_list = snap.san_list;
    }

    pub fn fen_matches_lenient(fen_a: &str, fen_b: &str) -> bool {
        let fields_a: Vec<&str> = fen_a.split_whitespace().collect();
        let fields_b: Vec<&str> = fen_b.split_whitespace().collect();
        if fields_a.len() < 4 || fields_b.len() < 4 {
            return false;
        }
        fields_a[0] == fields_b[0]
            && fields_a[1] == fields_b[1]
            && fields_a[2] == fields_b[2]
            && fields_a[3] == fields_b[3]
    }

    pub fn checked_king_square(&self) -> Option<(char, char)> {
        if !self.is_check() {
            return None;
        }
        let board = self.current_board();
        let side = board.side_to_move();
        for file in 'a'..='h' {
            for rank in '1'..='8' {
                if let Ok(Some(piece)) = board.occupant_of_square(file, rank)
                    && piece.piece_type() == PieceType::K && piece.color() == side {
                        return Some((file, rank));
                    }
            }
        }
        None
    }
}

const STANDARD_START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

fn is_valid_pgn_tag_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn escape_pgn_tag_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {}
            c => out.push(c),
        }
    }
    out
}

fn is_valid_pgn_result(val: &str) -> bool {
    matches!(val, "1-0" | "0-1" | "1/2-1/2" | "*")
}

/// Parse leading PGN `[Key "Value"]` header tag pairs without panicking on
/// malformed quotes, escapes, or missing brackets. Returns `(tags, remaining_movetext)`.
fn parse_pgn_headers(input: &str) -> (Vec<(String, String)>, &str) {
    let mut tags = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    loop {
        // Skip whitespace and any `%...` line escapes before tag pairs.
        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() {
                i += 1;
            } else if b == b'%' {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            } else {
                break;
            }
        }
        if i >= len || bytes[i] != b'[' {
            break;
        }
        let tag_start = i;
        i += 1; // consume '['
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'"'
            && bytes[i] != b']'
        {
            i += 1;
        }
        let key = input[key_start..i].trim();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'"' {
            // Not a valid header tag; stop header parsing at `tag_start`.
            i = tag_start;
            break;
        }
        i += 1; // consume opening '"'
        let mut value = String::new();
        let mut closed_quote = false;
        let mut chars = input[i..].char_indices();
        let mut consumed = 0usize;
        while let Some((offset, ch)) = chars.next() {
            consumed = offset + ch.len_utf8();
            if ch == '\\' {
                if let Some((esc_off, esc_ch)) = chars.next() {
                    consumed = esc_off + esc_ch.len_utf8();
                    value.push(esc_ch);
                }
            } else if ch == '"' {
                closed_quote = true;
                break;
            } else {
                value.push(ch);
            }
        }
        i += consumed;
        if !closed_quote {
            i = tag_start;
            break;
        }
        while i < len && bytes[i] != b']' && bytes[i] != b'\n' {
            i += 1;
        }
        if i < len && bytes[i] == b']' {
            i += 1;
        }
        if !key.is_empty() {
            tags.push((key.to_string(), value));
        }
    }

    (tags, &input[i..])
}

/// Tokenize PGN movetext, stripping `{...}` comments, `;...` line comments,
/// `%...` escape lines, nested `(...)` variations, `$N` NAGs, and move numbers.
/// Returns `(san_tokens, saw_game_termination_marker)`.
fn tokenize_pgn_movetext(input: &str) -> (Vec<String>, bool) {
    let mut tokens = Vec::new();
    let mut saw_termination = false;
    let mut current = String::new();
    let mut paren_depth: usize = 0;
    let mut in_brace_comment = false;
    let mut in_line_comment = false;
    let mut at_line_start = true;

    let flush_token = |buf: &mut String, out: &mut Vec<String>, terminated: &mut bool| -> bool {
        if buf.is_empty() {
            return false;
        }
        let raw = std::mem::take(buf);
        if *terminated {
            return true;
        }
        let tok = strip_move_number_prefix(&raw);
        if tok.is_empty() || tok.starts_with('$') {
            return false;
        }
        if matches!(tok, "1-0" | "0-1" | "1/2-1/2" | "*") {
            *terminated = true;
            return true;
        }
        out.push(tok.to_string());
        false
    };

    for ch in input.chars() {
        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
                at_line_start = true;
            }
            continue;
        }
        if in_brace_comment {
            if ch == '}' {
                in_brace_comment = false;
            }
            if ch == '\n' {
                at_line_start = true;
            }
            continue;
        }
        if at_line_start && ch == '%' {
            in_line_comment = true;
            at_line_start = false;
            continue;
        }
        match ch {
            '{' => {
                if paren_depth == 0 && flush_token(&mut current, &mut tokens, &mut saw_termination)
                {
                    break;
                }
                in_brace_comment = true;
                at_line_start = false;
            }
            ';' => {
                if paren_depth == 0 && flush_token(&mut current, &mut tokens, &mut saw_termination)
                {
                    break;
                }
                in_line_comment = true;
                at_line_start = false;
            }
            '(' => {
                if paren_depth == 0 && flush_token(&mut current, &mut tokens, &mut saw_termination)
                {
                    break;
                }
                paren_depth = paren_depth.saturating_add(1);
                at_line_start = false;
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                at_line_start = false;
            }
            c if c.is_whitespace() => {
                if paren_depth == 0 && flush_token(&mut current, &mut tokens, &mut saw_termination)
                {
                    break;
                }
                at_line_start = c == '\n';
            }
            c => {
                if paren_depth == 0 {
                    current.push(c);
                }
                at_line_start = false;
            }
        }
    }

    if paren_depth == 0 {
        let _ = flush_token(&mut current, &mut tokens, &mut saw_termination);
    }

    (tokens, saw_termination)
}

/// Strip leading move numbers such as `"1."`, `"1..."`, `"12.e4"`, `"12...Nf6"`.
/// Preserves game results like `"1-0"`, `"0-1"`, `"1/2-1/2"`.
fn strip_move_number_prefix(token: &str) -> &str {
    if matches!(token, "1-0" | "0-1" | "1/2-1/2" | "*") {
        return token;
    }
    let bytes = token.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i < bytes.len() && bytes[i] == b'.' {
        while i < bytes.len() && bytes[i] == b'.' {
            i += 1;
        }
        return &token[i..];
    }
    // Pure ellipsis token like `"..."`
    if !bytes.is_empty() && bytes.iter().all(|&b| b == b'.') {
        return "";
    }
    token
}

/// Normalize SAN move tokens for `rschess`: strip trailing annotation glyphs
/// (`!`, `?`) and map digit-zero castling (`0-0`, `0-0-0`) to `O-O` / `O-O-O`.
fn normalize_san_token(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['!', '?']);
    if let Some(suffix) = trimmed.strip_prefix("0-0-0") {
        format!("O-O-O{suffix}")
    } else if let Some(suffix) = trimmed.strip_prefix("0-0") {
        format!("O-O{suffix}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_fen_in_pgn_returns_err_instead_of_panicking() {
        // Exact error class reported from relay kind-64 PGN: rank 8 has only 7 squares.
        let bad_pgn = r#"[Event "Corrupt"]
[FEN "rnbqkbn/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"]

1. e4 e5 *"#;
        let err = GameState::from_pgn(bad_pgn).unwrap_err();
        assert!(err.contains("Invalid FEN"), "unexpected error: {err}");
    }

    #[test]
    fn non_ascii_en_passant_fen_returns_err_instead_of_panicking() {
        // 2-byte UTF-8 en-passant field previously panicked inside `rschess/src/fen.rs`.
        let bad_fen = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq é 0 1";
        assert!(GameState::from_fen(Some(bad_fen)).is_err());
    }

    #[test]
    fn custom_fen_pgn_replays_from_starting_fen() {
        let pgn = r#"[Event "Endgame"]
[SetUp "1"]
[FEN "4k3/8/8/8/8/8/4P3/4K3 w - - 0 1"]

1. e4 {advance pawn} (1. e3 Kf7) 1... Kf7 2. Kf2 *"#;
        let (gs, tags) = GameState::from_pgn(pgn).unwrap();
        assert_eq!(gs.san_list(), &["e4", "Kf7", "Kf2"]);
        assert_eq!(gs.total_moves(), 3);
        assert!(tags.iter().any(|(k, _)| k == "FEN"));
        assert!(gs.occupant('e', '4').is_some());
        assert!(gs.occupant('f', '2').is_some());
    }

    #[test]
    fn pgn_handles_comments_variations_nags_and_zero_castling() {
        let pgn = r#"[Event "Annotated"]
[Result "1-0"]

1. e4! {King's pawn} e5? $2 2. Nf3 Nc6 (2... d6 3. d4) 3. Bb5 a6 4. Ba4 Nf6 5. 0-0; line comment
Be7 1-0"#;
        let (gs, tags) = GameState::from_pgn(pgn).unwrap();
        assert_eq!(
            gs.san_list(),
            &["e4", "e5", "Nf3", "Nc6", "Bb5", "a6", "Ba4", "Nf6", "O-O", "Be7"]
        );
        assert!(tags.iter().any(|(k, v)| k == "Result" && v == "1-0"));
    }

    #[test]
    fn overflow_move_number_and_garbage_pgn_do_not_panic() {
        let huge_num = "999999999999999999999999999999. e4 e5 *";
        let (gs, _) = GameState::from_pgn(huge_num).unwrap();
        assert_eq!(gs.san_list(), &["e4", "e5"]);

        assert!(GameState::from_pgn("").is_err());
        assert!(GameState::from_pgn("not a chess game at all").is_err());
        assert!(GameState::from_pgn("[FEN \"unterminated").is_err());
    }

    #[test]
    fn to_pgn_formats_utc_date_without_local_clock() {
        let mut gs = GameState::new_game();
        gs.make_move_san("e4").unwrap();
        gs.make_move_san("e5").unwrap();

        // 2025-01-15 00:00:00 UTC
        let pgn = gs.to_pgn_at(1_736_899_200, vec![]).expect("pgn");
        assert!(pgn.contains("[Date \"2025.01.15\"]"), "got: {pgn}");

        // Out-of-range timestamp falls back cleanly to PGN's unknown-date marker.
        let pgn_unknown = gs.to_pgn_at(u64::MAX, vec![]).expect("pgn unknown date");
        assert!(
            pgn_unknown.contains("[Date \"????.??.??\"]"),
            "got: {pgn_unknown}"
        );

        // Explicit Date tag in extra_tags is preserved without duplicating Date.
        let pgn_custom = gs
            .to_pgn_at(0, vec![("Date".to_string(), "2026.04.01".to_string())])
            .expect("pgn custom date");
        assert!(pgn_custom.contains("[Date \"2026.04.01\"]"), "got: {pgn_custom}");
        assert!(!pgn_custom.contains("[Date \"1970.01.01\"]"), "got: {pgn_custom}");

        // Default `to_pgn` succeeds using UTC timestamp helper.
        let pgn_now = gs.to_pgn(vec![]).expect("to_pgn");
        assert!(pgn_now.contains("[Date \""), "got: {pgn_now}");
    }

    #[test]
    fn to_pgn_preserves_explicit_result_override_in_header_and_movetext() {
        let mut gs = GameState::new_game();
        gs.make_move_san("e4").unwrap();
        gs.make_move_san("e5").unwrap();

        for res in ["1-0", "0-1", "1/2-1/2", "*"] {
            let pgn = gs
                .to_pgn_at(
                    1_736_899_200,
                    vec![
                        ("White".to_string(), "Alice".to_string()),
                        ("Black".to_string(), "Bob".to_string()),
                        ("Result".to_string(), res.to_string()),
                        ("Termination".to_string(), "resignation".to_string()),
                    ],
                )
                .expect("pgn with explicit result");

            assert!(pgn.contains(&format!("[Result \"{res}\"]")), "got: {pgn}");
            assert!(pgn.ends_with(&format!("1. e4 e5 {res}")), "got: {pgn}");
            // Standard starting position must NOT emit SetUp/FEN tags.
            assert!(!pgn.contains("[SetUp "), "got: {pgn}");
            assert!(!pgn.contains("[FEN "), "got: {pgn}");

            // Seven Tag Roster must be emitted in exact canonical order.
            let lines: Vec<&str> = pgn.lines().collect();
            assert!(lines[0].starts_with("[Event "));
            assert!(lines[1].starts_with("[Site "));
            assert!(lines[2].starts_with("[Date "));
            assert!(lines[3].starts_with("[Round "));
            assert!(lines[4].starts_with("[White "));
            assert!(lines[5].starts_with("[Black "));
            assert!(lines[6].starts_with("[Result "));

            // Round-trip through `GameState::from_pgn`.
            let (parsed, tags) = GameState::from_pgn(&pgn).expect("round-trip pgn");
            assert_eq!(parsed.san_list(), &["e4", "e5"]);
            assert!(tags.iter().any(|(k, v)| k == "Result" && v == res));
            assert!(
                tags.iter()
                    .any(|(k, v)| k == "Termination" && v == "resignation")
            );
        }

        // Invalid Result overrides fail closed.
        assert!(
            gs.to_pgn_at(0, vec![("Result".to_string(), "2-0".to_string())])
                .is_err()
        );
    }

    #[test]
    fn to_pgn_escapes_quotes_backslashes_and_blocks_header_injection() {
        let mut gs = GameState::new_game();
        gs.make_move_san("e4").unwrap();

        let malicious_white = "Alice \"GM\" \\ path\r\n[Result \"1-0\"]\n[Black \"Spoof\"]";
        let malicious_black = "Bob\\The\"Player\"\0\t";
        let pgn = gs
            .to_pgn_at(
                1_736_899_200,
                vec![
                    ("White".to_string(), malicious_white.to_string()),
                    ("Black".to_string(), malicious_black.to_string()),
                ],
            )
            .expect("escaped pgn");

        // Must have exact 7 STR header lines + blank line + movetext line (no injected lines).
        let header_lines: Vec<&str> = pgn.lines().take_while(|l| !l.is_empty()).collect();
        assert_eq!(header_lines.len(), 7, "got headers: {header_lines:?}");
        assert!(
            header_lines[4].contains(r#"\"GM\" \\ path[Result \"1-0\"][Black \"Spoof\"]"#),
            "got White header: {}",
            header_lines[4]
        );

        let (parsed, tags) = GameState::from_pgn(&pgn).expect("round-trip escaped pgn");
        assert_eq!(parsed.san_list(), &["e4"]);
        assert_eq!(tags.len(), 7, "no extra injected tags: {tags:?}");
        assert_eq!(
            tags.iter().find(|(k, _)| k == "White").map(|(_, v)| v.as_str()),
            Some("Alice \"GM\" \\ path[Result \"1-0\"][Black \"Spoof\"]")
        );
        assert_eq!(
            tags.iter().find(|(k, _)| k == "Black").map(|(_, v)| v.as_str()),
            Some("Bob\\The\"Player\"")
        );
        assert_eq!(
            tags.iter().find(|(k, _)| k == "Result").map(|(_, v)| v.as_str()),
            Some("*")
        );

        // Malicious tag names are rejected.
        assert!(
            gs.to_pgn_at(0, vec![("Bad] [Tag".to_string(), "x".to_string())])
                .is_err()
        );
        assert!(
            gs.to_pgn_at(0, vec![("".to_string(), "x".to_string())])
                .is_err()
        );
    }

    #[test]
    fn to_pgn_emits_setup_and_fen_only_for_non_standard_start_positions() {
        let custom_fen = "4k3/8/8/8/8/8/4P3/4K3 w - - 0 1";
        let mut gs = GameState::from_fen(Some(custom_fen)).unwrap();
        gs.make_move_san("e4").unwrap();
        gs.make_move_san("Kf7").unwrap();

        let pgn = gs
            .to_pgn_at(1_736_899_200, vec![("Result".to_string(), "1-0".to_string())])
            .expect("custom fen pgn");
        assert!(pgn.contains("[SetUp \"1\"]\n"), "got: {pgn}");
        assert!(pgn.contains(&format!("[FEN \"{custom_fen}\"]\n")), "got: {pgn}");
        assert!(pgn.ends_with("1. e4 Kf7 1-0"), "got: {pgn}");

        let (parsed, tags) = GameState::from_pgn(&pgn).expect("round-trip custom fen");
        assert_eq!(parsed.san_list(), &["e4", "Kf7"]);
        assert!(tags.iter().any(|(k, v)| k == "SetUp" && v == "1"));
        assert!(tags.iter().any(|(k, v)| k == "FEN" && v == custom_fen));
        assert!(parsed.occupant('e', '4').is_some());
        assert!(parsed.occupant('f', '7').is_some());
    }

    #[test]
    fn from_fen_and_pgn_reject_crafted_en_passant_king_capture_and_missing_kings() {
        // Crafted FEN placing the black king on the en-passant captured square (e5)
        // with e6 as en-passant target; rschess would allow d5xe6 e.p. erasing the black king
        // and then panic in find_king().unwrap() during is_checkmate().
        let ep_king_fen = "8/8/8/3Pk3/8/8/8/4K3 w - e6 0 1";
        assert!(GameState::from_fen(Some(ep_king_fen)).is_err());

        let ep_king_pgn = format!(
            "[Event \"Crafted\"]\n[SetUp \"1\"]\n[FEN \"{ep_king_fen}\"]\n\n1. dxe6 *"
        );
        assert!(GameState::from_pgn(&ep_king_pgn).is_err());

        // Non-empty target or origin square on EP must also be rejected.
        assert!(GameState::from_fen(Some("4k3/4p3/8/3Pp3/8/8/8/4K3 w - e6 0 1")).is_err());
        assert!(GameState::from_fen(Some("4k3/8/4n3/3Pp3/8/8/8/4K3 w - e6 0 1")).is_err());
        // Wrong rank for side to move.
        assert!(GameState::from_fen(Some("4k3/8/8/3Pp3/8/8/8/4K3 w - e3 0 1")).is_err());
        // Missing black king.
        assert!(GameState::from_fen(Some("8/8/8/8/8/8/8/4K3 w - - 0 1")).is_err());

        // Legitimate en-passant position must still succeed and allow the capture.
        let valid_ep_fen = "4k3/8/8/3Pp3/8/8/8/4K3 w - e6 0 1";
        let mut gs = GameState::from_fen(Some(valid_ep_fen)).expect("valid en-passant FEN");
        gs.make_move_san("dxe6").expect("valid en-passant capture");
        assert!(gs.occupant('e', '6').is_some());
        assert!(gs.occupant('e', '5').is_none());
    }

    #[test]
    fn head_accessors_stay_pinned_to_live_head_while_stepping_history() {
        let mut gs = GameState::new_game();
        gs.make_move_san("e4").unwrap();
        gs.make_move_san("e5").unwrap();
        gs.make_move_san("Nf3").unwrap();
        let live_fen = gs.head_fen();
        let live_movetext = gs.head_movetext();
        assert!(!gs.is_viewing_history());
        assert_eq!(gs.head_side_to_move(), Color::Black);

        assert!(gs.step_back());
        assert!(gs.step_back());
        assert!(gs.is_viewing_history());
        assert_eq!(gs.pointer(), 1);
        // Viewed cursor is at ply 1 (Black to move after 1. e4), while head stays at ply 3.
        assert_ne!(gs.fen(), live_fen);
        assert_eq!(gs.head_fen(), live_fen);
        assert_eq!(gs.head_movetext(), live_movetext);
        assert_eq!(gs.head_side_to_move(), Color::Black);

        // Step to ply 0 (White to move at cursor, Black to move at live head).
        gs.go_to_start();
        assert_eq!(gs.side_to_move(), Color::White);
        assert_eq!(gs.head_side_to_move(), Color::Black);

        // Failed move does not disturb history pointer.
        assert!(gs.make_move_san("INVALID").is_err());
        assert_eq!(gs.pointer(), 0);
        assert!(gs.is_viewing_history());
    }
}

