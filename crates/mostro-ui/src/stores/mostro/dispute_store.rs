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
    #[allow(clippy::should_implement_trait)]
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

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::SellerRefunded
                | Self::Settled
                | Self::Released
                | Self::CooperativelyCanceled
        )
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
    #[allow(clippy::should_implement_trait)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
}

/// Hard upper bound on in-memory dispute records to prevent unbounded growth (`L5`).
pub const MAX_DISPUTES: usize = 500;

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
        .or_else(|| event.tags.iter().find(|t| t.kind() == "created_at"))
        .and_then(|t| t.content())
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&ts| ts > 0);

    Some(Dispute {
        dispute_id,
        status,
        initiator,
        daemon_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs() as i64,
        published_at,
        event_id: Some(event.id.to_hex()),
    })
}

/// Pure monotonic upsert into a dispute list (testable without Dioxus runtime).
/// - Rejects older revisions (`dispute.created_at < existing.created_at`).
/// - Applies NIP-01 tie-breaker on equal `created_at` (lexicographically smallest `event_id` wins).
/// - Refuses terminal → non-terminal and `InProgress → Initiated` regressions.
/// - Bounds the list to [`MAX_DISPUTES`], evicting oldest terminal disputes first (`L5`).
pub(crate) fn upsert_in_vec(list: &mut Vec<Dispute>, dispute: Dispute) -> bool {
    if let Some(existing) = list.iter_mut().find(|d| d.dispute_id == dispute.dispute_id) {
        if dispute.created_at < existing.created_at {
            return false;
        }
        if dispute.created_at == existing.created_at
            && let (Some(cand_id), Some(exist_id)) =
                (dispute.event_id.as_deref(), existing.event_id.as_deref())
            && cand_id >= exist_id
        {
            return false;
        }
        if existing.status.is_terminal() && !dispute.status.is_terminal() {
            return false;
        }
        if existing.status == DisputeStatus::InProgress
            && dispute.status == DisputeStatus::Initiated
        {
            return false;
        }
        *existing = dispute;
    } else {
        list.push(dispute);
        while list.len() > MAX_DISPUTES {
            // Prefer evicting the oldest terminal dispute first; fall back to oldest overall.
            let evict_idx = list
                .iter()
                .enumerate()
                .filter(|(_, d)| d.status.is_terminal())
                .min_by_key(|(_, d)| d.created_at)
                .map(|(i, _)| i)
                .or_else(|| {
                    list.iter()
                        .enumerate()
                        .min_by_key(|(_, d)| d.created_at)
                        .map(|(i, _)| i)
                });
            match evict_idx {
                Some(idx) => {
                    list.swap_remove(idx);
                }
                None => break,
            }
        }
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
fn mark_terminal_status(dispute_id: &str, target: DisputeStatus, reason: &str) {
    let now = crate::platform::timestamp::now_secs() as i64;
    let mut list = DISPUTES.write();
    let mut changed = false;
    if let Some(d) = list.iter_mut().find(|d| d.dispute_id == dispute_id)
        && !d.status.is_terminal()
    {
        d.status = target;
        d.created_at = d.created_at.max(now);
        changed = true;
    }
    drop(list);
    if changed {
        log::debug!("dispute {dispute_id} advanced to {target:?} via {reason}");
    }
}

pub fn mark_auto_closed_by_release(dispute_id: &str) {
    mark_terminal_status(dispute_id, DisputeStatus::Released, "seller release");
}

/// Defense-in-depth dispute auto-close on cooperative cancel.
pub fn mark_auto_closed_by_cancel(dispute_id: &str) {
    mark_terminal_status(
        dispute_id,
        DisputeStatus::CooperativelyCanceled,
        "cooperative cancel",
    );
}

/// Immediately advance local dispute status when `Action::AdminSettled` arrives.
pub fn mark_admin_settled(dispute_id: &str) {
    mark_terminal_status(dispute_id, DisputeStatus::Settled, "admin settle");
}

/// Immediately advance local dispute status when `Action::AdminCanceled` arrives.
pub fn mark_admin_canceled(dispute_id: &str) {
    mark_terminal_status(dispute_id, DisputeStatus::SellerRefunded, "admin cancel");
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
            event_id: Some("22".repeat(32)),
        };
        let older = Dispute {
            dispute_id: "disp-1".to_string(),
            status: DisputeStatus::Initiated,
            daemon_pubkey: "aa".repeat(32),
            created_at: 100,
            published_at: Some(100),
            initiator: DisputeInitiator::Unknown,
            event_id: Some("11".repeat(32)),
        };
        let mut list = vec![newer.clone()];
        assert!(
            !upsert_in_vec(&mut list, older),
            "older dispute event must not overwrite newer state"
        );
        assert_eq!(list[0].status, DisputeStatus::Settled);

        // Even with a newer created_at, a non-terminal event must never reopen a terminal dispute.
        let reopen = Dispute {
            dispute_id: "disp-1".to_string(),
            status: DisputeStatus::InProgress,
            daemon_pubkey: "aa".repeat(32),
            created_at: 300,
            published_at: Some(100),
            initiator: DisputeInitiator::Unknown,
            event_id: Some("00".repeat(32)),
        };
        assert!(
            !upsert_in_vec(&mut list, reopen),
            "terminal dispute status must be immutable against non-terminal regressions"
        );
        assert_eq!(list[0].status, DisputeStatus::Settled);
    }

    #[test]
    fn parse_dispute_event_supports_legacy_created_at_tag_and_ignores_non_positive() {
        let daemon = Keys::generate();
        let legacy = EventBuilder::new(Kind::Custom(38386), "")
            .tag(Tag::parse(["d", "disp-legacy"]).unwrap())
            .tag(Tag::parse(["s", "in-progress"]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "dispute"]).unwrap())
            .tag(Tag::parse(["created_at", "1700000050"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let parsed = parse_dispute_event(&legacy).expect("legacy tag parses");
        assert_eq!(parsed.published_at, Some(1_700_000_050));

        let zero_ts = EventBuilder::new(Kind::Custom(38386), "")
            .tag(Tag::parse(["d", "disp-zero"]).unwrap())
            .tag(Tag::parse(["s", "initiated"]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "dispute"]).unwrap())
            .tag(Tag::parse(["published_at", "0"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        assert_eq!(parse_dispute_event(&zero_ts).unwrap().published_at, None);
    }

    #[test]
    fn upsert_in_vec_enforces_nip01_tiebreak_in_progress_guard_and_cap() {
        let daemon_hex = "aa".repeat(32);
        let in_prog = Dispute {
            dispute_id: "disp-tie".to_string(),
            status: DisputeStatus::InProgress,
            daemon_pubkey: daemon_hex.clone(),
            created_at: 500,
            published_at: None,
            initiator: DisputeInitiator::Buyer,
            event_id: Some("11".repeat(32)),
        };
        let mut list = vec![in_prog];

        // InProgress -> Initiated regression must be rejected even with newer timestamp (`L5`).
        let regress = Dispute {
            dispute_id: "disp-tie".to_string(),
            status: DisputeStatus::Initiated,
            daemon_pubkey: daemon_hex.clone(),
            created_at: 600,
            published_at: None,
            initiator: DisputeInitiator::Buyer,
            event_id: Some("00".repeat(32)),
        };
        assert!(!upsert_in_vec(&mut list, regress));
        assert_eq!(list[0].status, DisputeStatus::InProgress);

        // Equal created_at with larger event_id loses NIP-01 tie-breaker; smaller wins.
        let lose_tie = Dispute {
            dispute_id: "disp-tie".to_string(),
            status: DisputeStatus::Settled,
            daemon_pubkey: daemon_hex.clone(),
            created_at: 500,
            published_at: None,
            initiator: DisputeInitiator::Buyer,
            event_id: Some("22".repeat(32)),
        };
        assert!(!upsert_in_vec(&mut list, lose_tie));
        let win_tie = Dispute {
            dispute_id: "disp-tie".to_string(),
            status: DisputeStatus::Settled,
            daemon_pubkey: daemon_hex.clone(),
            created_at: 500,
            published_at: None,
            initiator: DisputeInitiator::Buyer,
            event_id: Some("00".repeat(32)),
        };
        assert!(upsert_in_vec(&mut list, win_tie));
        assert_eq!(list[0].status, DisputeStatus::Settled);

        // Exceeding MAX_DISPUTES evicts oldest terminal disputes first, preserving active ones.
        let mut bounded: Vec<Dispute> = Vec::new();
        for i in 0..MAX_DISPUTES {
            upsert_in_vec(
                &mut bounded,
                Dispute {
                    dispute_id: format!("term-{i}"),
                    status: DisputeStatus::Settled,
                    daemon_pubkey: daemon_hex.clone(),
                    created_at: 100 + i as i64,
                    published_at: None,
                    initiator: DisputeInitiator::Unknown,
                    event_id: None,
                },
            );
        }
        upsert_in_vec(
            &mut bounded,
            Dispute {
                dispute_id: "active-oldest".to_string(),
                status: DisputeStatus::InProgress,
                daemon_pubkey: daemon_hex,
                created_at: 1,
                published_at: None,
                initiator: DisputeInitiator::Buyer,
                event_id: None,
            },
        );
        assert_eq!(bounded.len(), MAX_DISPUTES);
        assert!(bounded.iter().any(|d| d.dispute_id == "active-oldest"));
        assert!(!bounded.iter().any(|d| d.dispute_id == "term-0"));
    }
}
