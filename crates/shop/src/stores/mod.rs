pub use nostrblue_core::stores::{
    auth_store, entity_store, event_cache, map_store, media, nostr_client, nwc_store,
    payto_targets_cache, profiles, publish_queue, relay, settings_store, signer, social,
    subscription_manager, ui,
};

pub mod pin_boards_store {
    pub use nostrblue_protocol::pinboards::{BoardDomainId, PinContentType, PinGeoHint};
    pub use nostrblue_shared_ui::ports::PinReferencePort as PinReference;
}

pub mod dms {
    use nostr_sdk::prelude::PublicKey;

    pub fn open_conversation_with(pubkey: String) {
        if let Some(port) = nostrblue_core::lifecycle::dms_action_port() {
            port.open_conversation_with(pubkey);
        }
    }

    pub fn get_dm_draft_peek(pubkey: &str) -> String {
        nostrblue_core::lifecycle::dms_action_port()
            .map(|p| p.get_dm_draft_peek(pubkey))
            .unwrap_or_default()
    }

    pub fn set_dm_draft(pubkey: &str, draft: String) {
        if let Some(port) = nostrblue_core::lifecycle::dms_action_port() {
            port.set_dm_draft(pubkey, draft);
        }
    }

    pub async fn inbox_relay_urls_for(pubkey: PublicKey) -> Vec<String> {
        match nostrblue_core::lifecycle::dms_action_port() {
            Some(port) => port.inbox_relay_urls_for(pubkey).await,
            None => Vec::new(),
        }
    }
}

pub mod shop_database;
pub mod shop_store;
