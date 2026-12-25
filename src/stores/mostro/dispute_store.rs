//! Mostro dispute events (NIP-33 kind 38386).
//!
//! Disputes are published by the daemon as parameterized replaceable
//! events. Tags:
//! - `d` = dispute_id (UUID)
//! - `s` = dispute status (kebab-case: initiated, in-progress, seller-refunded,
//!   settled, released)
//! - `initiator` = "buyer" or "seller"
//! - `y` = platform tag (e.g. ["mostro", optional_instance_name])
//! - `z` = "dispute"
//!
//! Content is empty — all data is in tags.

use dioxus::prelude::*;
use nostr::event::Event;
use serde::{Deserialize, Serialize};

/// NIP-33 dispute event kind (matches `mostro_core::prelude::NOSTR_DISPUTE_EVENT_KIND`).
pub const DISPUTE_EVENT_KIND: u16 = 38386;

/// Lifecycle status of a dispute as published by the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisputeStatus {
    Initiated,
    InProgress,
    SellerRefunded,
    Settled,
    Released,
    CooperativelyCanceled,
}

impl DisputeStatus {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "initiated" => Some(Self::Initiated),
            "in-progress" => Some(Self::InProgress),
            "seller-refunded" => Some(Self::SellerRefunded),
            "settled" => Some(Self::Settled),
            "released" => Some(Self::Released),
            "cooperatively-canceled" => Some(Self::CooperativelyCanceled),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Initiated => "Initiated",
            Self::InProgress => "In Progress",
            Self::SellerRefunded => "Seller Refunded",
            Self::Settled => "Settled",
            Self::Released => "Released",
            Self::CooperativelyCanceled => "Cooperatively Canceled",
        }
    }
}

/// Who initiated the dispute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisputeInitiator {
    Buyer,
    Seller,
    Unknown,
}

impl DisputeInitiator {
    pub fn from_str(s: &str) -> Self {
        match s {
            "buyer" => Self::Buyer,
            "seller" => Self::Seller,
            _ => Self::Unknown,
        }
    }
}

/// A parsed dispute record from a kind 38386 event.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Dispute {
    pub dispute_id: String,
    pub status: DisputeStatus,
    pub initiator: DisputeInitiator,
    pub daemon_pubkey: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<i64>,
}

/// Global reactive list of disputes.
pub static DISPUTES: GlobalSignal<Vec<Dispute>> = Signal::global(Vec::new);

/// Parse a kind 38386 event into a `Dispute` record.
/// Returns `None` if the event fails signature/platform validation.
pub fn parse_dispute_event(event: &Event) -> Option<Dispute> {
    if event.kind.as_u16() != DISPUTE_EVENT_KIND {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }
    let has_y = event.tags.iter().any(|t| {
        t.kind() == "y"
            && t.as_slice().get(1).map(|s| s.as_str()) == Some("mostro")
    });
    let has_z = event.tags.iter().any(|t| {
        t.kind() == "z"
            && t.as_slice().get(1).map(|s| s.as_str()) == Some("dispute")
    });
    if !has_y || !has_z {
        return None;
    }

    let dispute_id = event.tags.identifier()?.to_string();

    let status = event
        .tags
        .iter()
        .find(|t| t.kind() == "s")
        .and_then(|t| t.content())
        .and_then(DisputeStatus::from_str)?;

    let initiator = event
        .tags
        .iter()
        .find(|t| t.kind() == "initiator")
        .and_then(|t| t.content())
        .map(DisputeInitiator::from_str)
        .unwrap_or(DisputeInitiator::Unknown);

    let published_at = event
        .tags
        .iter()
        .find(|t| t.kind() == "published_at")
        .and_then(|t| t.content())
        .and_then(|s| s.parse::<i64>().ok());

    Some(Dispute {
        dispute_id,
        status,
        initiator,
        daemon_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs() as i64,
        published_at,
    })
}

/// Pure monotonic upsert into a dispute list (testable without Dioxus runtime).
/// Rejects older revisions (`dispute.created_at < existing.created_at`).
pub(crate) fn upsert_in_vec(list: &mut Vec<Dispute>, dispute: Dispute) -> bool {
    if let Some(existing) = list.iter_mut().find(|d| d.dispute_id == dispute.dispute_id) {
        if dispute.created_at < existing.created_at {
            return false;
        }
        *existing = dispute;
    } else {
        list.push(dispute);
    }
    true
}

/// Add or update a dispute in the global list (upsert by `dispute_id`, monotonic by `created_at`).
pub fn upsert(dispute: Dispute) {
    // Reject disputes authored by a different daemon when a daemon is configured.
    if let Some(cfg) = super::node_config::try_get()
        && !cfg.pubkey.is_empty()
        && !dispute.daemon_pubkey.eq_ignore_ascii_case(&cfg.pubkey)
    {
        return;
    }
    let mut list = DISPUTES.write();
    upsert_in_vec(&mut list, dispute);
}

/// Look up a dispute by its ID.
pub fn find_by_id(id: &str) -> Option<Dispute> {
    DISPUTES.read().iter().find(|d| d.dispute_id == id).cloned()
}

/// Filter disputes for a specific daemon pubkey (case-insensitive hex compare).
pub fn filter_for_daemon(daemon_pk: &str) -> Vec<Dispute> {
    DISPUTES
        .read()
        .iter()
        .filter(|d| d.daemon_pubkey.eq_ignore_ascii_case(daemon_pk))
        .cloned()
        .collect()
}

/// Clear all disputes (used on logout/daemon switch).
pub fn clear_all() {
    *DISPUTES.write() = Vec::new();
}

/// C2: defense-in-depth dispute auto-close on trade release.
///
/// When the seller releases funds during an open dispute, the daemon
/// auto-closes the dispute to `Settled` and republishes the kind 38386
/// event (see `mostro/src/app/dispute.rs:252-333` and
/// `docs/DISPUTE_AUTO_CLOSE_ON_USER_RESOLUTION.md`). The dispute monitor
/// at `client.rs:1699-1751` picks up the republished event eventually,
/// but there's a latency window between the GiftWrap-channel `Released`
/// arriving and the kind 38386 republish.
///
/// This helper lets `apply_mostro_action` proactively advance the dispute
/// store when it sees a `Released` action on a trade that has an open
/// dispute — closing the gap.
pub fn mark_auto_closed_by_release(dispute_id: &str) {
    let mut list = DISPUTES.write();
    let mut changed = false;
    if let Some(d) = list.iter_mut().find(|d| d.dispute_id == dispute_id)
        && matches!(d.status, DisputeStatus::Initiated | DisputeStatus::InProgress)
    {
        d.status = DisputeStatus::Released;
        changed = true;
    }
    drop(list);
    if changed {
        log::debug!(
            "dispute {dispute_id} auto-advanced to Released via seller release"
        );
    }
}

/// Defense-in-depth dispute auto-close on cooperative cancel.
pub fn mark_auto_closed_by_cancel(dispute_id: &str) {
    let mut list = DISPUTES.write();
    let mut changed = false;
    if let Some(d) = list.iter_mut().find(|d| d.dispute_id == dispute_id)
        && matches!(d.status, DisputeStatus::Initiated | DisputeStatus::InProgress)
    {
        d.status = DisputeStatus::CooperativelyCanceled;
        changed = true;
    }
    drop(list);
    if changed {
        log::debug!(
            "dispute {dispute_id} auto-advanced to CooperativelyCanceled via cooperative cancel"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::*;

    #[test]
    fn parse_dispute_event_requires_y_z_tags_and_extracts_published_at() {
        let daemon = Keys::generate();
        let valid = EventBuilder::new(Kind::Custom(38386), "")
            .custom_created_at(Timestamp::from(1_700_000_200))
            .tag(Tag::parse(["d", "disp-1"]).unwrap())
            .tag(Tag::parse(["s", "initiated"]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "dispute"]).unwrap())
            .tag(Tag::parse(["published_at", "1700000100"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let parsed = parse_dispute_event(&valid).expect("valid dispute must parse");
        assert_eq!(parsed.dispute_id, "disp-1");
        assert_eq!(parsed.status, DisputeStatus::Initiated);
        assert_eq!(parsed.published_at, Some(1_700_000_100));

        // Missing z=dispute tag must be rejected.
        let missing_z = EventBuilder::new(Kind::Custom(38386), "")
            .tag(Tag::parse(["d", "disp-2"]).unwrap())
            .tag(Tag::parse(["s", "initiated"]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        assert!(parse_dispute_event(&missing_z).is_none());
    }

    #[test]
    fn upsert_in_vec_is_monotonic_by_created_at() {
        let newer = Dispute {
            dispute_id: "disp-1".to_string(),
            status: DisputeStatus::Settled,
            daemon_pubkey: "aa".repeat(32),
            created_at: 200,
            published_at: Some(100),
            initiator: DisputeInitiator::Unknown,
        };
        let older = Dispute {
            dispute_id: "disp-1".to_string(),
            status: DisputeStatus::Initiated,
            daemon_pubkey: "aa".repeat(32),
            created_at: 100,
            published_at: Some(100),
            initiator: DisputeInitiator::Unknown,
        };
        let mut list = vec![newer.clone()];
        assert!(
            !upsert_in_vec(&mut list, older),
            "older dispute event must not overwrite newer state"
        );
        assert_eq!(list[0].status, DisputeStatus::Settled);
    }
}
