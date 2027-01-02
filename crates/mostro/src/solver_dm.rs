//! Serbero / trusted dispute assistant solver DM parser (`mostro` v0.20.5).
//!
//! Serbero sends NIP-44 wrapped kind-14 `Action::SendDm` messages (`Payload::TextMessage`)
//! from its advertised pubkey (`kind-38385` `serbero` tag) directly to the human solver's
//! pubkey when handing off a dispute or when automated mediation cannot start.

use mostro_core::prelude::{Action, Payload};
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const HEADER_SEPARATOR: &str = " · ";
const HANDOFF_PREFIX: &str = "handed off:";

/// A parsed DM delivered from a trusted dispute assistant (e.g., Serbero) to the solver.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SolverDm {
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispute_id: Option<String>,
    pub sender_pubkey: String,
    pub recipient_pubkey: String,
    pub subject: String,
    pub text: String,
    pub created_at: i64,
    #[serde(default)]
    pub dismissed: bool,
}

impl SolverDm {
    /// True when the assistant is asking a human solver to take over this dispute.
    pub fn needs_action(&self) -> bool {
        needs_action(&self.subject)
    }

    /// Human-readable reason extracted from the subject (e.g. `conflicting claims`).
    pub fn reason(&self) -> String {
        handoff_reason(&self.subject)
    }
}

/// Cap a future-dated event timestamp to `now_secs` so malicious clocks can't pin
/// a message permanently at the top of the inbox.
pub fn capped_created_at(event_secs: i64, now_secs: i64) -> i64 {
    event_secs.min(now_secs)
}

/// Extract the subject line from a Serbero DM body: what follows
/// `Dispute <id> · ` on the first line, or the whole trimmed first line.
pub fn subject_from_text(text: &str) -> String {
    let first = text.lines().next().unwrap_or_default().trim();
    match first.split_once(HEADER_SEPARATOR) {
        Some((head, subject)) if head.starts_with("Dispute ") => subject.trim().to_string(),
        _ => first.to_string(),
    }
}

/// True for subjects asking a human solver to take over a dispute.
pub fn needs_action(subject: &str) -> bool {
    let lower = subject.to_ascii_lowercase();
    lower.starts_with("handed off") || lower.starts_with("mediation could not start")
}

/// Human-readable reason from a subject that needs action.
pub fn handoff_reason(subject: &str) -> String {
    subject
        .strip_prefix(HANDOFF_PREFIX)
        .or_else(|| {
            let lower = subject.to_ascii_lowercase();
            lower
                .strip_prefix(HANDOFF_PREFIX)
                .map(|_| &subject[HANDOFF_PREFIX.len()..])
        })
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or(subject)
        .replace('_', " ")
}

fn first_uuid_in_slice(s: &str) -> Option<String> {
    for token in s.split(|c: char| !c.is_ascii_hexdigit() && c != '-') {
        if token.len() == 36
            && let Ok(uuid) = Uuid::parse_str(token)
        {
            return Some(uuid.to_string());
        }
    }
    None
}

/// Extract the dispute UUID from a DM body when `MessageKind.id` is `None` (`L2`).
///
/// Inspects the first 2 header lines first so a UUID quoted deeper inside a
/// chat transcript never hijacks the dispute link; falls back to scanning the
/// full body only if no UUID appears in the header lines.
pub fn extract_dispute_id_from_text(text: &str) -> Option<String> {
    for line in text.lines().take(2) {
        if let Some(id) = first_uuid_in_slice(line) {
            return Some(id);
        }
    }
    first_uuid_in_slice(text)
}

/// Parse and authenticate a kind-14 `Action::SendDm` from a trusted assistant
/// sender (`trusted_senders`, e.g. `[node_cfg.serbero]`) addressed to `admin_keys`.
pub fn parse_solver_dm(
    event: &Event,
    admin_keys: &Keys,
    trusted_senders: &[PublicKey],
    now_secs: i64,
) -> Option<SolverDm> {
    if event.kind != Kind::PrivateDirectMessage {
        return None;
    }
    if !trusted_senders.contains(&event.pubkey) {
        return None;
    }
    // Must be addressed to this admin/solver key.
    let admin_pk = admin_keys.public_key();
    if !event.tags.public_keys().any(|pk| pk == admin_pk) {
        return None;
    }

    let unwrapped = mostro_core::transport::unwrap_message_nip44(event, admin_keys).ok()??;
    if !trusted_senders.contains(&unwrapped.sender) {
        return None;
    }

    let inner = unwrapped.message.get_inner_message_kind();
    if inner.action != Action::SendDm {
        return None;
    }
    let text = match &inner.payload {
        Some(Payload::TextMessage(body)) if !body.trim().is_empty() => body.clone(),
        _ => return None,
    };

    let dispute_id = inner
        .id
        .map(|u| u.to_string())
        .or_else(|| extract_dispute_id_from_text(&text));
    let subject = subject_from_text(&text);

    Some(SolverDm {
        event_id: event.id.to_hex(),
        dispute_id,
        sender_pubkey: unwrapped.sender.to_hex(),
        recipient_pubkey: admin_pk.to_hex(),
        subject,
        text,
        created_at: capped_created_at(event.created_at.as_secs() as i64, now_secs),
        dismissed: false,
    })
}

/// Build the relay filter for kind-14 messages from `trusted` assistants to `admin`.
pub fn solver_dm_filter(trusted: &[PublicKey], admin: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .authors(trusted.iter().copied())
        .pubkey(admin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mostro_core::prelude::{Message, WrapOptions};
    use mostro_core::transport::wrap_message_nip44;

    const DISPUTE: &str = "58511141-6e3f-4b87-9c4a-1f2e3d4c5b6a";

    fn make_dm(
        author: &Keys,
        to: &Keys,
        id: Option<Uuid>,
        action: Action,
        payload: Option<Payload>,
    ) -> Event {
        let message = Message::new_dm(id, None, action, payload);
        wrap_message_nip44(&message, author, author, to.public_key(), WrapOptions::default())
            .expect("wrap")
    }

    #[test]
    fn parses_serbero_handoff_dm_and_extracts_subject() {
        let serbero = Keys::generate();
        let solver = Keys::generate();
        let id = Uuid::parse_str(DISPUTE).unwrap();
        let body = format!("Dispute {DISPUTE} · handed off: conflicting_claims\nSummary: buyer sent receipt.");
        let ev = make_dm(
            &serbero,
            &solver,
            Some(id),
            Action::SendDm,
            Some(Payload::TextMessage(body.clone())),
        );
        let dm = parse_solver_dm(&ev, &solver, &[serbero.public_key()], 2_000_000_000)
            .expect("accepted");
        assert_eq!(dm.dispute_id.as_deref(), Some(DISPUTE));
        assert_eq!(dm.subject, "handed off: conflicting_claims");
        assert!(dm.needs_action());
        assert_eq!(dm.reason(), "conflicting claims");
        assert_eq!(dm.text, body);
    }

    #[test]
    fn links_dispute_id_from_body_when_message_id_missing() {
        let serbero = Keys::generate();
        let solver = Keys::generate();
        let body = format!("mediation could not start\ndispute: {DISPUTE}\nreason: timeout");
        let ev = make_dm(
            &serbero,
            &solver,
            None,
            Action::SendDm,
            Some(Payload::TextMessage(body)),
        );
        let dm = parse_solver_dm(&ev, &solver, &[serbero.public_key()], 2_000_000_000)
            .expect("accepted");
        assert_eq!(dm.dispute_id.as_deref(), Some(DISPUTE));
        assert!(dm.needs_action());
    }

    #[test]
    fn rejects_untrusted_sender_and_non_send_dm_actions() {
        let stranger = Keys::generate();
        let serbero = Keys::generate();
        let solver = Keys::generate();

        let bad_author = make_dm(
            &stranger,
            &solver,
            None,
            Action::SendDm,
            Some(Payload::TextMessage("spoof".into())),
        );
        assert!(parse_solver_dm(&bad_author, &solver, &[serbero.public_key()], 2_000_000_000).is_none());

        let wrong_action = make_dm(
            &serbero,
            &solver,
            Some(Uuid::parse_str(DISPUTE).unwrap()),
            Action::AdminSettle,
            None,
        );
        assert!(parse_solver_dm(&wrong_action, &solver, &[serbero.public_key()], 2_000_000_000).is_none());
    }

    #[test]
    fn caps_future_timestamps() {
        assert_eq!(capped_created_at(5_000, 1_000), 1_000);
        assert_eq!(capped_created_at(900, 1_000), 900);
    }

    #[test]
    fn prefers_uuid_in_first_two_header_lines_over_body_transcript() {
        let quoted = "11111111-1111-4111-8111-111111111111";
        let text = format!(
            "Escalation notice\nDispute: {DISPUTE}\nTranscript:\nBuyer mentioned order {quoted}"
        );
        assert_eq!(extract_dispute_id_from_text(&text).as_deref(), Some(DISPUTE));
        // Falls back to body only if absent in first 2 lines.
        let fallback_text = format!("Line 1\nLine 2\nReferenced dispute: {quoted}");
        assert_eq!(
            extract_dispute_id_from_text(&fallback_text).as_deref(),
            Some(quoted)
        );
    }
}
