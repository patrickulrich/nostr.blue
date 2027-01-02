use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JesterContent {
    pub version: String,
    pub kind: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fen: Option<String>,
    #[serde(rename = "move", skip_serializing_if = "Option::is_none")]
    pub mv: Option<String>,
    #[serde(default)]
    pub history: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub termination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draw_offered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub const JESTER_CONTENT_KIND_START: u8 = 0;
pub const JESTER_CONTENT_KIND_MOVE: u8 = 1;
/// Non-move chat / control payload (`kind: 2` in upstream Jester v0).
/// Used for standalone draw offers, resignations, draw agreements, and
/// abandonment claims so upstream Jester v0 clients never stall trying to
/// parse a `kind: 1` event with a missing `"move"` field.
pub const JESTER_CONTENT_KIND_CONTROL: u8 = 2;

impl JesterContent {
    /// Build a Jester v0 Start event (`kind: 0`).
    ///
    /// Per the Jester v0 specification, the Start event creator always plays White
    /// and makes the opening move (ply 1). Emitting `player_color: "black"` causes a
    /// ply-0 deadlock against upstream Jester v0 clients (which ignore `player_color`
    /// and wait for the creator to move first), so new challenges always normalize
    /// `player_color` to `"white"`.
    pub fn new_start(_player_color: rschess::Color) -> Self {
        Self {
            version: "0".to_string(),
            kind: JESTER_CONTENT_KIND_START,
            fen: None,
            mv: None,
            history: vec![],
            nonce: Some(format!("{:08x}", rand::random::<u32>())),
            player_color: Some("white".to_string()),
            result: None,
            termination: None,
            draw_offered: None,
            message: None,
        }
    }

    pub fn new_move(fen: &str, san: &str, history: &[String]) -> Self {
        let mut full_history = history.to_vec();
        full_history.push(san.to_string());
        Self {
            version: "0".to_string(),
            kind: JESTER_CONTENT_KIND_MOVE,
            fen: Some(fen.to_string()),
            mv: Some(san.to_string()),
            history: full_history,
            nonce: None,
            player_color: None,
            result: None,
            termination: None,
            draw_offered: None,
            message: None,
        }
    }

    #[cfg(test)]
    pub fn new_end(fen: &str, san: &str, history: &[String], result: &str, termination: &str) -> Self {
        let mut content = Self::new_move(fen, san, history);
        content.result = Some(result.to_string());
        content.termination = Some(termination.to_string());
        content
    }

    /// Build an upstream-compatible standalone draw offer (`kind: 2`) at the
    /// current ply without emitting a malformed `kind: 1` move event.
    pub fn new_draw_offer(fen: &str, history: &[String]) -> Self {
        Self {
            version: "0".to_string(),
            kind: JESTER_CONTENT_KIND_CONTROL,
            fen: Some(fen.to_string()),
            mv: None,
            history: history.to_vec(),
            nonce: None,
            player_color: None,
            result: None,
            termination: None,
            draw_offered: Some(true),
            message: Some("Draw offered".to_string()),
        }
    }

    /// Build an upstream-compatible terminal control event (`kind: 2` — resignation,
    /// draw agreement, or abandonment) without emitting an invalid `kind: 1` move
    /// event or duplicating the last move onto `history`.
    pub fn new_terminal(fen: &str, history: &[String], result: &str, termination: &str) -> Self {
        let msg = match termination {
            "resignation" => format!("Resigned ({result})"),
            "draw_agreement" => format!("Draw agreed ({result})"),
            "abandonment" => format!("Abandonment claimed ({result})"),
            other if !other.is_empty() => format!("Game ended: {other} ({result})"),
            _ => format!("Game ended ({result})"),
        };
        Self {
            version: "0".to_string(),
            kind: JESTER_CONTENT_KIND_CONTROL,
            fen: Some(fen.to_string()),
            mv: None,
            history: history.to_vec(),
            nonce: None,
            player_color: None,
            result: Some(result.to_string()),
            termination: Some(termination.to_string()),
            draw_offered: None,
            message: Some(msg),
        }
    }

    pub fn parse(event_content: &str) -> Option<Self> {
        serde_json::from_str(event_content).ok()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_offer_and_terminal_use_jester_v0_control_kind_not_move_kind() {
        let history = vec!["e4".to_string(), "e5".to_string()];

        let offer = JesterContent::new_draw_offer("rnbqkbnr/pppp1ppp/8/4p3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq - 0 2", &history);
        let offer_val: serde_json::Value = serde_json::from_str(&offer.to_json()).unwrap();
        assert_eq!(offer_val["version"], "0");
        assert_eq!(offer_val["kind"], JESTER_CONTENT_KIND_CONTROL);
        assert!(offer_val.get("move").is_none());
        assert_eq!(offer_val["draw_offered"], true);
        assert_eq!(offer_val["history"], serde_json::json!(["e4", "e5"]));
        assert!(offer_val["message"].is_string());

        let resign = JesterContent::new_terminal("", &history, "0-1", "resignation");
        let resign_val: serde_json::Value = serde_json::from_str(&resign.to_json()).unwrap();
        assert_eq!(resign_val["kind"], JESTER_CONTENT_KIND_CONTROL);
        assert!(resign_val.get("move").is_none());
        assert_eq!(resign_val["result"], "0-1");
        assert_eq!(resign_val["termination"], "resignation");
        assert_eq!(resign_val["history"], serde_json::json!(["e4", "e5"]));

        let mv = JesterContent::new_move("", "Nf3", &history);
        let mv_val: serde_json::Value = serde_json::from_str(&mv.to_json()).unwrap();
        assert_eq!(mv_val["kind"], JESTER_CONTENT_KIND_MOVE);
        assert_eq!(mv_val["move"], "Nf3");
        assert_eq!(mv_val["history"], serde_json::json!(["e4", "e5", "Nf3"]));
    }

    #[test]
    fn parses_upstream_jester_v0_chat_and_move_payloads() {
        let upstream_chat = r#"{"version":"0","kind":2,"message":"good game!"}"#;
        let parsed_chat = JesterContent::parse(upstream_chat).unwrap();
        assert_eq!(parsed_chat.kind, JESTER_CONTENT_KIND_CONTROL);
        assert_eq!(parsed_chat.message.as_deref(), Some("good game!"));
        assert!(parsed_chat.history.is_empty());

        let upstream_move = r#"{"version":"0","kind":1,"fen":"rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1","move":"e4","history":["e4"]}"#;
        let parsed_move = JesterContent::parse(upstream_move).unwrap();
        assert_eq!(parsed_move.kind, JESTER_CONTENT_KIND_MOVE);
        assert_eq!(parsed_move.mv.as_deref(), Some("e4"));
        assert_eq!(parsed_move.history, vec!["e4"]);
    }

    #[test]
    fn new_start_enforces_jester_v0_creator_as_white() {
        let start_from_black = JesterContent::new_start(rschess::Color::Black);
        assert_eq!(start_from_black.kind, JESTER_CONTENT_KIND_START);
        assert_eq!(start_from_black.player_color.as_deref(), Some("white"));
    }
}
