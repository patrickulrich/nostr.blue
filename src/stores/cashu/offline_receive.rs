use crate::platform::storage;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingOfflineToken {
    pub id: String,
    pub token_string: String,
    pub mint_url: String,
    pub value: u64,
    pub stored_at: u64,
}

pub static PENDING_OFFLINE_TOKENS: GlobalSignal<Vec<PendingOfflineToken>> =
    Signal::global(Vec::new);

const STORAGE_KEY: &str = "pending_offline_tokens";

fn persist_tokens(tokens: &[PendingOfflineToken]) -> Result<(), String> {
    storage::set(STORAGE_KEY, tokens)
}

pub fn load_pending_offline_tokens() {
    if let Ok(tokens) = storage::get::<Vec<PendingOfflineToken>>(STORAGE_KEY) {
        *PENDING_OFFLINE_TOKENS.write() = tokens;
    }
}

pub async fn store_offline_token(
    token_string: String,
    mint_url: String,
    value: u64,
) -> Result<(), String> {
    let id = uuid::Uuid::new_v4().to_string();
    let pending = PendingOfflineToken {
        id,
        token_string,
        mint_url,
        value,
        stored_at: crate::platform::timestamp::now_millis(),
    };
    let mut tokens = PENDING_OFFLINE_TOKENS.write();
    tokens.push(pending);
    persist_tokens(&tokens)?;
    log::info!(
        "Stored offline token, {} pending total",
        tokens.len()
    );
    Ok(())
}

async fn remove_offline_token(id: &str) {
    let mut tokens = PENDING_OFFLINE_TOKENS.write();
    tokens.retain(|t| t.id != id);
    if let Err(e) = persist_tokens(&tokens) {
        log::warn!("Failed to persist offline token removal: {}", e);
    }
}

pub async fn redeem_offline_tokens() {
    let tokens_to_redeem = PENDING_OFFLINE_TOKENS.read().clone();
    if tokens_to_redeem.is_empty() {
        return;
    }
    log::info!(
        "Starting offline token redemption for {} tokens",
        tokens_to_redeem.len()
    );
    for token in tokens_to_redeem {
        match super::receive::receive_tokens(token.token_string.clone()).await {
            Ok(received) => {
                log::info!(
                    "Redeemed offline token: {} sats from {}",
                    received,
                    token.mint_url
                );
                remove_offline_token(&token.id).await;
            }
            Err(e) => {
                log::warn!(
                    "Failed to redeem offline token ({} sats from {}): {}",
                    token.value,
                    token.mint_url,
                    e
                );
            }
        }
    }
}

/// Singleton latch for [`start_offline_redemption_watcher`]: wallet init
/// calls it every time a wallet is loaded, and each call used to add
/// another 5s poll loop.
static OFFLINE_REDEMPTION_FLIGHT: crate::stores::payto_targets_cache::SingleFlight =
    crate::stores::payto_targets_cache::SingleFlight::new();

/// Watch for offline → online transitions and redeem stored offline tokens.
/// A second call while the watcher is running is a no-op; the guard travels
/// into the task, so the latch is released if that task is ever dropped.
pub fn start_offline_redemption_watcher() {
    let Some(flight) = OFFLINE_REDEMPTION_FLIGHT.acquire() else {
        log::debug!("offline redemption watcher already running; not starting another");
        return;
    };
    spawn(async move {
        let _flight = flight;
        let mut was_online = *crate::stores::ui::online_status::ONLINE_STATUS.read();
        loop {
            crate::platform::timer::sleep_ms(5000).await;
            let is_online = *crate::stores::ui::online_status::ONLINE_STATUS.read();
            if !was_online && is_online {
                log::info!("Online status changed: offline -> online, redeeming offline tokens");
                redeem_offline_tokens().await;
            }
            was_online = is_online;
        }
    });
}
