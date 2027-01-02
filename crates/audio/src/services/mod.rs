pub use nostrblue_core::services::{
    admission_policy, brainstorm, btc_price, geocoding, interaction_counts, lnurl, mempool, nip05,
    openlibrary, profile_stats, search, search_relays, social_graph, url_metadata, wavlake, yadio,
};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub use nostrblue_core::services::cloud_backup;

pub mod payments {
    pub use nostrblue_core::services::payments::*;
    pub mod rails {
        pub use nostrblue_core::services::payments::lightning_dispatch;
    }
}

pub mod aggregation {
    use nostr::event::{Event as NostrEvent, EventId};
    use nostr::key::PublicKey;
    use std::collections::HashMap;
    use std::time::Duration;

    pub use nostrblue_core::lifecycle::VerifiedZapSummary;
    pub use nostrblue_core::services::interaction_counts::InteractionCounts;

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

    pub async fn resolve_coordinate_zap_recipients(
        _client: Option<&std::sync::Arc<nostr_sdk::client::Client>>,
        coordinate: &str,
    ) -> Vec<PublicKey> {
        let Some(port) = nostrblue_core::lifecycle::engagement_port() else {
            return Vec::new();
        };
        port.resolve_coordinate_zap_recipients(coordinate.to_string())
            .await
    }

    pub fn verified_zap_for_coordinate_map(
        receipt: &NostrEvent,
        allowed_by_coord: &HashMap<String, Vec<PublicKey>>,
    ) -> Option<(VerifiedZapSummary, String)> {
        nostrblue_core::lifecycle::engagement_port()?
            .verified_zap_for_coordinate_map(receipt, allowed_by_coord)
    }
}

pub mod music_explore;
pub mod podcasts;

pub use podcasts::podcast_index;
pub use podcasts::podcast_rss;
