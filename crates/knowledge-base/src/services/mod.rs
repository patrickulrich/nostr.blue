pub use nostrblue_core::services::*;

pub mod aggregation {
    use nostr::event::{Event as NostrEvent, EventId};
    use nostr::key::PublicKey;
    use std::collections::HashMap;
    use std::time::Duration;

    pub use nostrblue_core::lifecycle::VerifiedZapSummary;
    pub use nostrblue_core::services::interaction_counts::InteractionCounts;

    pub const COUNTS_FIRST_LOAD_BACKFILL: Duration = Duration::from_secs(6);

    pub async fn fetch_interaction_counts_batch(
        event_ids: Vec<EventId>,
        timeout: Duration,
    ) -> Result<HashMap<String, InteractionCounts>, String> {
        let Some(port) = nostrblue_core::lifecycle::engagement_port() else {
            return Ok(HashMap::new());
        };
        port.fetch_interaction_counts_batch(event_ids, timeout.as_secs().max(1))
            .await
    }

    pub async fn fetch_local_db_counts(
        event_ids: &[EventId],
    ) -> HashMap<String, InteractionCounts> {
        let Some(port) = nostrblue_core::lifecycle::engagement_port() else {
            return HashMap::new();
        };
        port.fetch_local_db_counts(event_ids.to_vec()).await
    }

    pub async fn prime_zap_recipient_pubkeys(pubkeys: &[PublicKey]) {
        if let Some(port) = nostrblue_core::lifecycle::engagement_port() {
            port.prime_zap_recipient_pubkeys(pubkeys.to_vec()).await;
        }
    }

    pub fn allowed_zap_recipients(event: &NostrEvent) -> Vec<PublicKey> {
        nostrblue_core::lifecycle::engagement_port()
            .map(|p| p.allowed_zap_recipients(event))
            .unwrap_or_else(|| vec![event.pubkey])
    }

    pub fn verified_zap_for_recipients(
        receipt: &NostrEvent,
        target_event_id: Option<&EventId>,
        allowed: &[PublicKey],
    ) -> Option<VerifiedZapSummary> {
        nostrblue_core::lifecycle::engagement_port()?
            .verified_zap_for_recipients(receipt, target_event_id, allowed)
    }

    pub fn verified_zap_for_coordinate_recipients(
        receipt: &NostrEvent,
        expected_coord: Option<&str>,
        allowed: Option<&[PublicKey]>,
    ) -> Option<(VerifiedZapSummary, String)> {
        nostrblue_core::lifecycle::engagement_port()?
            .verified_zap_for_coordinate_recipients(receipt, expected_coord, allowed)
    }

    pub fn verified_zap_with_comment_for_coordinate(
        receipt: &NostrEvent,
        expected_coord: Option<&str>,
        allowed: Option<&[PublicKey]>,
    ) -> Option<(VerifiedZapSummary, String, Option<String>)> {
        let (summary, coord) = nostrblue_core::lifecycle::engagement_port()?
            .verified_zap_with_comment_for_coordinate(receipt, expected_coord, allowed)?;
        let comment = summary.comment.clone();
        Some((summary, coord, comment))
    }
}
