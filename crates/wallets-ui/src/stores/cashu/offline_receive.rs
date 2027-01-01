use crate::platform::{secure_storage, storage};
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{format_cashu_amount, normalize_cashu_unit};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingOfflineToken {
    pub id: String,
    pub token_string: String,
    pub mint_url: String,
    pub value: u64,
    #[serde(default = "super::types::default_unit")]
    pub unit: String,
    pub stored_at: u64,
    #[serde(default)]
    pub preimages: Vec<String>,
    #[serde(default)]
    pub require_dleq: bool,
}

pub static PENDING_OFFLINE_TOKENS: GlobalSignal<Vec<PendingOfflineToken>> =
    Signal::global(Vec::new);

const LEGACY_STORAGE_KEY: &str = "pending_offline_tokens";
const STORAGE_KEY_PREFIX: &str = "pending_offline_tokens/";

fn scoped_storage_key() -> Option<String> {
    crate::stores::auth_store::get_pubkey().map(|pk| format!("{STORAGE_KEY_PREFIX}{pk}"))
}

fn persist_tokens(tokens: &[PendingOfflineToken]) -> Result<(), String> {
    let key = scoped_storage_key()
        .ok_or_else(|| "Cannot persist offline tokens without an active account".to_string())?;
    if tokens.is_empty() {
        let _ = secure_storage::delete_secret(&key);
        return Ok(());
    }
    let json = serde_json::to_string(tokens)
        .map_err(|e| format!("Failed to serialize pending offline tokens: {e}"))?;
    secure_storage::set_secret(&key, &json)
}

/// Clear in-memory pending offline tokens on logout so bearer ecash tokens
/// never leak into a subsequent account's session.
pub fn clear_pending_offline_tokens() {
    PENDING_OFFLINE_TOKENS.write().clear();
}

pub fn load_pending_offline_tokens() {
    let Some(key) = scoped_storage_key() else {
        PENDING_OFFLINE_TOKENS.write().clear();
        return;
    };
    let mut loaded: Vec<PendingOfflineToken> = secure_storage::get_secret(&key)
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    // One-time migration from the pre-scoping plaintext key.
    if let Ok(legacy) = storage::get::<Vec<PendingOfflineToken>>(LEGACY_STORAGE_KEY) {
        if !legacy.is_empty() {
            for item in legacy {
                if !loaded.iter().any(|existing| existing.id == item.id) {
                    loaded.push(item);
                }
            }
            if persist_tokens(&loaded).is_ok() {
                let _ = storage::delete(LEGACY_STORAGE_KEY);
            }
        } else {
            let _ = storage::delete(LEGACY_STORAGE_KEY);
        }
    }
    *PENDING_OFFLINE_TOKENS.write() = loaded;
}

pub async fn store_offline_token(
    token_string: String,
    mint_url: String,
    value: u64,
) -> Result<(), String> {
    let unit = super::receive::parse_token_summary_offline(&token_string)
        .map(|(_, _, u, _)| u)
        .unwrap_or_else(|_| "sat".to_string());
    store_offline_token_unit(token_string, mint_url, value, unit).await
}

pub async fn store_offline_token_unit(
    token_string: String,
    mint_url: String,
    value: u64,
    unit: String,
) -> Result<(), String> {
    store_offline_token_with_options(token_string, mint_url, value, unit, Vec::new(), true).await
}

pub async fn store_offline_token_with_options(
    token_string: String,
    mint_url: String,
    value: u64,
    unit: String,
    preimages: Vec<String>,
    require_dleq: bool,
) -> Result<(), String> {
    let id = uuid::Uuid::new_v4().to_string();
    let pending = PendingOfflineToken {
        id,
        token_string,
        mint_url,
        value,
        unit: normalize_cashu_unit(&unit),
        stored_at: crate::platform::timestamp::now_millis(),
        preimages,
        require_dleq,
    };
    {
        let mut tokens = PENDING_OFFLINE_TOKENS.write();
        tokens.push(pending);
        persist_tokens(&tokens)?;
        log::info!("Stored offline token, {} pending total", tokens.len());
    }
    if let Err(e) = secure_storage::flush_web_vault().await {
        log::warn!("Failed to flush web vault after storing offline token: {}", e);
    }
    Ok(())
}

async fn remove_offline_token(id: &str) {
    {
        let mut tokens = PENDING_OFFLINE_TOKENS.write();
        tokens.retain(|t| t.id != id);
        if let Err(e) = persist_tokens(&tokens) {
            log::warn!("Failed to persist offline token removal: {}", e);
        }
    }
    if let Err(e) = secure_storage::flush_web_vault().await {
        log::warn!("Failed to flush web vault after removing offline token: {}", e);
    }
}

pub async fn redeem_offline_tokens() {
    if !crate::stores::auth_store::is_authenticated() {
        return;
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let tokens_to_redeem = PENDING_OFFLINE_TOKENS.peek().clone();
    if tokens_to_redeem.is_empty() {
        return;
    }
    log::info!(
        "Starting offline token redemption for {} tokens",
        tokens_to_redeem.len()
    );
    for token in tokens_to_redeem {
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        match super::receive::receive_tokens_with_details(
            token.token_string.clone(),
            super::receive::ReceiveTokensOptions {
                preimages: token.preimages.clone(),
                require_dleq: token.require_dleq,
            },
        )
        .await
        {
            Ok(summary) => {
                log::info!(
                    "Redeemed offline token: {} from {}",
                    format_cashu_amount(summary.amount, &summary.unit),
                    token.mint_url
                );
                if crate::stores::auth_store::session_current(session_gen) {
                    remove_offline_token(&token.id).await;
                }
            }
            Err(e) => {
                // Prune strictly permanently spent tokens; NEVER prune transiently
                // pending tokens (`TokenPending`) or transient network errors.
                if super::errors::is_token_spent_error_string(&e)
                    && !super::errors::is_token_pending_error_string(&e)
                {
                    log::info!(
                        "Pruning permanently spent offline token ({} from {}): {}",
                        format_cashu_amount(token.value, &token.unit),
                        token.mint_url,
                        e
                    );
                    if crate::stores::auth_store::session_current(session_gen) {
                        remove_offline_token(&token.id).await;
                    }
                } else {
                    log::warn!(
                        "Failed to redeem offline token ({} from {}), keeping for retry: {}",
                        format_cashu_amount(token.value, &token.unit),
                        token.mint_url,
                        e
                    );
                }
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
    crate::platform::spawn::spawn_forever_catch_unwind(
        "cashu_offline_redemption_watcher",
        async move {
            let _flight = flight;
            let mut was_online = *crate::stores::ui::online_status::ONLINE_STATUS.peek();
            // Drain any queued offline tokens immediately on startup if already online.
            if was_online
                && crate::stores::auth_store::is_authenticated()
                && !PENDING_OFFLINE_TOKENS.peek().is_empty()
            {
                log::info!("Already online at startup with queued offline tokens, redeeming...");
                redeem_offline_tokens().await;
            }
            loop {
                crate::platform::timer::sleep_ms(5000).await;
                let is_online = *crate::stores::ui::online_status::ONLINE_STATUS.peek();
                if !was_online && is_online && crate::stores::auth_store::is_authenticated() {
                    log::info!(
                        "Online status changed: offline -> online, redeeming offline tokens"
                    );
                    redeem_offline_tokens().await;
                }
                was_online = is_online;
            }
        },
    );
}
