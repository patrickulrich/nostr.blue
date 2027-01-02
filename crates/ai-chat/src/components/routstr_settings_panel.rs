use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{GlobeIcon, RefreshIcon, ShieldIcon};
#[cfg(feature = "direct_digital_payments")]
use crate::components::icons::KeyIcon;
#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
use crate::components::icons::WalletIcon;
#[cfg(feature = "direct_digital_payments")]
use crate::components::LightningInvoicePanel;
use crate::hooks::use_stale_guard::{use_stale_guard, StaleGuard};
use crate::hooks::ProviderStateSync;
use crate::platform;
#[cfg(feature = "direct_digital_payments")]
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::services::routstr::{
    self, RoutstrBalance, RoutstrHistoryEntry, RoutstrNodeListing,
    ROUTSTR_PROVIDER_ANNOUNCEMENT_KIND,
};
#[cfg(feature = "direct_digital_payments")]
use crate::services::routstr::{RoutstrLightningInvoice, RoutstrRefundResult};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Filter, Kind};
#[cfg(feature = "direct_digital_payments")]
use nostrblue_ui::toast::{consume_toast, ToastOptions};
#[cfg(feature = "direct_digital_payments")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "direct_digital_payments")]
use std::time::Duration;

#[cfg(feature = "direct_digital_payments")]
const ROUTSTR_PENDING_REFUND_PREFIX: &str = "nostr_blue_routstr_pending_refund_";
#[cfg(feature = "direct_digital_payments")]
const ROUTSTR_PENDING_INVOICE_PREFIX: &str = "nostr_blue_routstr_pending_invoice_";
#[cfg(feature = "direct_digital_payments")]
const ROUTSTR_PENDING_RECOVERY_BOLT11_PREFIX: &str = "nostr_blue_routstr_recovery_bolt11_";
#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
const ROUTSTR_PENDING_CASHU_TOKEN_PREFIX: &str = "nostr_blue_routstr_pending_cashu_token_";
#[cfg(feature = "direct_digital_payments")]
const PENDING_INVOICE_MAX_AGE_MS: u64 = 2 * 60 * 60 * 1000;
#[cfg(feature = "direct_digital_payments")]
const PENDING_INVOICE_EXPIRY_GRACE_SECS: u64 = 300;

#[cfg(feature = "direct_digital_payments")]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PersistedRoutstrInvoice {
    invoice: RoutstrLightningInvoice,
    saved_at_ms: u64,
}

#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PersistedPendingCashuToken {
    token: String,
    amount_sats: u64,
    purpose: String,
    base_url: Option<String>,
    saved_at_ms: u64,
}

#[cfg(feature = "direct_digital_payments")]
fn pending_refund_storage_key(account_key: &str) -> String {
    format!("{ROUTSTR_PENDING_REFUND_PREFIX}{account_key}")
}

#[cfg(feature = "direct_digital_payments")]
fn pending_invoice_storage_key(purpose: &str, account_key: &str) -> String {
    format!("{ROUTSTR_PENDING_INVOICE_PREFIX}{purpose}_{account_key}")
}

#[cfg(feature = "direct_digital_payments")]
fn pending_recovery_bolt11_storage_key(account_key: &str) -> String {
    format!("{ROUTSTR_PENDING_RECOVERY_BOLT11_PREFIX}{account_key}")
}

#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
fn pending_cashu_token_storage_key(account_key: &str) -> String {
    format!("{ROUTSTR_PENDING_CASHU_TOKEN_PREFIX}{account_key}")
}

#[cfg(feature = "direct_digital_payments")]
fn load_pending_recovery_bolt11(account_key: &str) -> Option<String> {
    platform::secure_storage::get_secret(&pending_recovery_bolt11_storage_key(account_key))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(feature = "direct_digital_payments")]
async fn save_pending_recovery_bolt11(account_key: &str, bolt11: &str) {
    let trimmed = bolt11.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Err(e) = platform::secure_storage::set_secret_async(
        &pending_recovery_bolt11_storage_key(account_key),
        trimmed,
    )
    .await
    {
        log::warn!("Failed to persist Routstr recovery BOLT11 invoice: {e}");
    }
}

#[cfg(feature = "direct_digital_payments")]
async fn clear_pending_recovery_bolt11(account_key: &str) {
    if let Err(e) = platform::secure_storage::delete_secret_async(
        &pending_recovery_bolt11_storage_key(account_key),
    )
    .await
    {
        log::warn!("Failed to clear persisted Routstr recovery BOLT11 invoice: {e}");
    }
}

#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
fn load_pending_cashu_token(account_key: &str) -> Option<PersistedPendingCashuToken> {
    let raw = platform::secure_storage::get_secret(&pending_cashu_token_storage_key(account_key))?;
    let parsed: PersistedPendingCashuToken = serde_json::from_str(&raw).ok()?;
    if parsed.token.trim().is_empty() {
        return None;
    }
    Some(parsed)
}

#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
async fn save_pending_cashu_token(account_key: &str, record: &PersistedPendingCashuToken) {
    if let Ok(json) = serde_json::to_string(record)
        && let Err(e) = platform::secure_storage::set_secret_async(
            &pending_cashu_token_storage_key(account_key),
            &json,
        )
        .await
    {
        log::warn!("Failed to persist pending Routstr Cashu bearer token: {e}");
    }
}

#[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
async fn clear_pending_cashu_token(account_key: &str) {
    if let Err(e) = platform::secure_storage::delete_secret_async(
        &pending_cashu_token_storage_key(account_key),
    )
    .await
    {
        log::warn!("Failed to clear persisted pending Routstr Cashu bearer token: {e}");
    }
}

#[cfg(feature = "direct_digital_payments")]
fn peek_account_key() -> String {
    crate::stores::ai_chat_store::account_key_for_pubkey(
        crate::stores::auth_store::AUTH_STATE
            .peek()
            .pubkey
            .as_deref(),
    )
}

#[cfg(feature = "direct_digital_payments")]
async fn persist_routstr_api_key_detached(
    new_key: String,
    base_url: Option<String>,
    session_gen: u64,
) {
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let mut next = crate::stores::ai_provider_store::load_provider_state()
        .await
        .unwrap_or_else(|_| {
            crate::stores::ai_provider_store::load_cached_provider_state().unwrap_or_default()
        });
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    next.routstr_api_key = Some(new_key);
    if next.routstr_base_url.is_none() && base_url.is_some() {
        next.routstr_base_url = base_url;
    }
    if let Err(e) =
        crate::stores::ai_provider_store::cache_provider_state_for_session(&next, session_gen)
    {
        log::warn!("Failed caching detached Routstr API key: {e}");
        return;
    }
    crate::stores::ai_provider_store::schedule_provider_state_save_for_session(next, session_gen);
}

#[cfg(feature = "direct_digital_payments")]
fn load_pending_routstr_refund(account_key: &str) -> Option<RoutstrRefundResult> {
    let raw = platform::secure_storage::get_secret(&pending_refund_storage_key(account_key))?;
    let parsed: RoutstrRefundResult = serde_json::from_str(&raw).ok()?;
    parsed.token.as_ref().filter(|t| !t.trim().is_empty())?;
    Some(parsed)
}

#[cfg(feature = "direct_digital_payments")]
async fn save_pending_routstr_refund(account_key: &str, refund: &RoutstrRefundResult) {
    if let Ok(json) = serde_json::to_string(refund)
        && let Err(e) = platform::secure_storage::set_secret_async(
            &pending_refund_storage_key(account_key),
            &json,
        )
        .await
    {
        log::warn!("Failed to persist Routstr refund token: {e}");
    }
}

#[cfg(feature = "direct_digital_payments")]
async fn clear_pending_routstr_refund(account_key: &str) {
    if let Err(e) =
        platform::secure_storage::delete_secret_async(&pending_refund_storage_key(account_key))
            .await
    {
        log::warn!("Failed to clear persisted Routstr refund token: {e}");
    }
}

#[cfg(feature = "direct_digital_payments")]
pub(crate) fn load_pending_routstr_invoice(
    purpose: &str,
    account_key: &str,
) -> Option<RoutstrLightningInvoice> {
    let raw =
        platform::secure_storage::get_secret(&pending_invoice_storage_key(purpose, account_key))?;
    let parsed: PersistedRoutstrInvoice = serde_json::from_str(&raw).ok()?;
    let now_ms = platform::timestamp::now_millis();
    let now_secs = now_ms / 1000;
    let too_old = now_ms.saturating_sub(parsed.saved_at_ms) > PENDING_INVOICE_MAX_AGE_MS;
    let expired_past_grace = parsed.invoice.expires_at.is_some_and(|exp| {
        exp > 0 && now_secs > exp.saturating_add(PENDING_INVOICE_EXPIRY_GRACE_SECS)
    });
    if too_old || expired_past_grace {
        return None;
    }
    Some(parsed.invoice)
}

#[cfg(feature = "direct_digital_payments")]
pub(crate) async fn save_pending_routstr_invoice(
    purpose: &str,
    account_key: &str,
    invoice: &RoutstrLightningInvoice,
) {
    let record = PersistedRoutstrInvoice {
        invoice: invoice.clone(),
        saved_at_ms: platform::timestamp::now_millis(),
    };
    if let Ok(json) = serde_json::to_string(&record)
        && let Err(e) = platform::secure_storage::set_secret_async(
            &pending_invoice_storage_key(purpose, account_key),
            &json,
        )
        .await
    {
        log::warn!("Failed to persist pending Routstr invoice: {e}");
    }
    if let Some(bolt11) = invoice.bolt11.as_deref() {
        save_pending_recovery_bolt11(account_key, bolt11).await;
    }
}

#[cfg(feature = "direct_digital_payments")]
pub(crate) async fn clear_pending_routstr_invoice(purpose: &str, account_key: &str) {
    if let Err(e) = platform::secure_storage::delete_secret_async(&pending_invoice_storage_key(
        purpose,
        account_key,
    ))
    .await
    {
        log::warn!("Failed to clear pending Routstr invoice: {e}");
    }
}

#[component]
pub fn RoutstrSettingsPanel(sync: ProviderStateSync, provider_state_ready: bool) -> Element {
    let ProviderStateSync { state, save, .. } = sync;
    let mut api_key_input = use_signal(String::new);
    let mut key_saving = use_signal(|| false);
    let mut key_error = use_signal(|| None::<String>);
    let mut node_url_input = use_signal(String::new);
    let mut node_url_error = use_signal(|| None::<String>);
    let mut discovered_nodes = use_signal(Vec::<RoutstrNodeListing>::new);
    let mut nodes_loading = use_signal(|| false);
    let mut nodes_error = use_signal(|| None::<String>);
    let mut show_directory = use_signal(|| false);
    let mut balance = use_signal(|| None::<RoutstrBalance>);
    let mut balance_loading = use_signal(|| false);
    let mut balance_error = use_signal(|| None::<String>);
    let mut history_entries = use_signal(Vec::<RoutstrHistoryEntry>::new);
    let mut history_loading = use_signal(|| false);
    let mut history_error = use_signal(|| None::<String>);
    let mut show_history = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_amount = use_signal(|| "1000".to_string());
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_invoice = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_routstr_invoice("topup", &account_key)
    });
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_poll_paused = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_checking = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_loading = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut topup_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut cashu_token_input = use_signal(String::new);
    #[cfg(feature = "direct_digital_payments")]
    let mut cashu_loading = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut cashu_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut cashu_success = use_signal(|| None::<String>);
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut wallet_fund_sats = use_signal(|| "1000".to_string());
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut wallet_selected_mint = use_signal(String::new);
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut wallet_fund_loading = use_signal(|| false);
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut wallet_claim_loading = use_signal(|| false);
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut pending_cashu_token = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_cashu_token(&account_key)
    });
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut pending_cashu_copied = use_signal(|| false);
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut pending_cashu_action_loading = use_signal(|| false);
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let mut pending_cashu_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut saved_recovery_bolt11 = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_recovery_bolt11(&account_key)
    });
    #[cfg(feature = "direct_digital_payments")]
    let mut recover_bolt11_input = use_signal(|| {
        saved_recovery_bolt11.peek().clone().unwrap_or_default()
    });
    #[cfg(feature = "direct_digital_payments")]
    let mut recover_loading = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut recover_error = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let mut recover_success = use_signal(|| None::<String>);
    #[cfg(feature = "direct_digital_payments")]
    let toast = consume_toast();
    #[cfg(feature = "direct_digital_payments")]
    let mut refund_result = use_signal(|| {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        load_pending_routstr_refund(&account_key)
    });
    #[cfg(feature = "direct_digital_payments")]
    let mut refund_copied = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut refund_loading = use_signal(|| false);
    #[cfg(feature = "direct_digital_payments")]
    let mut refund_error = use_signal(|| None::<String>);
    let mut last_loaded_pair = use_signal(|| (None::<String>, None::<String>));
    let request_generation = use_stale_guard();
    let history_guard = use_stale_guard();
    let key_save_guard = use_stale_guard();

    let current_api_key = state.read().routstr_api_key.clone();
    let current_base_url = state.read().routstr_base_url.clone();
    let effective_root = routstr::normalize_routstr_root(current_base_url.as_deref());

    // Keep node URL input synced when state loads
    use_effect(move || {
        let base = state.read().routstr_base_url.clone().unwrap_or_default();
        if node_url_input.peek().is_empty() && !base.is_empty() {
            node_url_input.set(base);
        }
    });

    // Reset all local Routstr form/balance/history/payment signals and reload
    // account-scoped persisted state when the active Nostr account changes.
    {
        let mut last_account_key = use_signal(crate::stores::ai_chat_store::current_account_key);
        use_effect(move || {
            let account_key = crate::stores::ai_chat_store::current_account_key();
            if *last_account_key.peek() != account_key {
                #[cfg(feature = "direct_digital_payments")]
                last_account_key.set(account_key.clone());
                #[cfg(not(feature = "direct_digital_payments"))]
                last_account_key.set(account_key);
                request_generation.bump();
                history_guard.bump();
                key_save_guard.bump();
                api_key_input.set(String::new());
                key_saving.set(false);
                key_error.set(None);
                node_url_input.set(String::new());
                node_url_error.set(None);
                balance.set(None);
                balance_loading.set(false);
                balance_error.set(None);
                history_entries.set(Vec::new());
                history_loading.set(false);
                history_error.set(None);
                show_history.set(false);
                last_loaded_pair.set((None, None));
                #[cfg(feature = "direct_digital_payments")]
                {
                    topup_invoice.set(load_pending_routstr_invoice("topup", &account_key));
                    topup_poll_paused.set(false);
                    topup_checking.set(false);
                    topup_loading.set(false);
                    topup_error.set(None);
                    cashu_token_input.set(String::new());
                    cashu_loading.set(false);
                    cashu_error.set(None);
                    cashu_success.set(None);
                    refund_result.set(load_pending_routstr_refund(&account_key));
                    refund_copied.set(false);
                    refund_loading.set(false);
                    refund_error.set(None);
                    let next_bolt11 = load_pending_recovery_bolt11(&account_key);
                    recover_bolt11_input.set(next_bolt11.clone().unwrap_or_default());
                    saved_recovery_bolt11.set(next_bolt11);
                    recover_loading.set(false);
                    recover_error.set(None);
                    recover_success.set(None);
                    #[cfg(feature = "cashu")]
                    {
                        wallet_fund_loading.set(false);
                        wallet_claim_loading.set(false);
                        pending_cashu_token.set(load_pending_cashu_token(&account_key));
                        pending_cashu_copied.set(false);
                        pending_cashu_action_loading.set(false);
                        pending_cashu_error.set(None);
                    }
                }
            }
        });
    }

    // Balance loader: re-fetch when api_key or custom node URL changes
    use_effect(move || {
        if !provider_state_ready {
            return;
        }
        let key = state.read().routstr_api_key.clone();
        let base = state.read().routstr_base_url.clone();
        let pair = (key.clone(), base.clone());
        if *last_loaded_pair.read() == pair {
            return;
        }
        last_loaded_pair.set(pair);
        balance.set(None);
        balance_error.set(None);
        let generation = request_generation.bump();

        let Some(key) = key else {
            return;
        };
        load_routstr_balance(
            balance,
            balance_loading,
            balance_error,
            base,
            key,
            Some((request_generation, generation)),
        );
    });

    // Invoice payment polling loop
    #[cfg(feature = "direct_digital_payments")]
    {
        use_future(move || async move {
            let mut attempts = 0u32;
            let mut last_invoice_id: Option<String> = None;
            loop {
                let invoice = topup_invoice.read().clone();
                let paused = *topup_poll_paused.read();
                let Some(invoice) = invoice else {
                    attempts = 0;
                    last_invoice_id = None;
                    platform::timer::sleep_ms(5000).await;
                    continue;
                };
                if paused {
                    platform::timer::sleep_ms(2000).await;
                    continue;
                }
                let is_fresh_invoice =
                    last_invoice_id.as_deref() != Some(invoice.invoice_id.as_str());
                if is_fresh_invoice {
                    last_invoice_id = Some(invoice.invoice_id.clone());
                    attempts = 0;
                } else {
                    platform::timer::sleep_ms(5000).await;
                }
                if topup_invoice
                    .peek()
                    .as_ref()
                    .map(|inv| inv.invoice_id.as_str())
                    != Some(invoice.invoice_id.as_str())
                    || *topup_poll_paused.peek()
                {
                    continue;
                }
                attempts += 1;
                if attempts > 60 {
                    topup_error.set(Some(
                        "Automatic payment polling paused. Click \"Check Payment Status\" if you already paid."
                            .to_string(),
                    ));
                    topup_poll_paused.set(true);
                    attempts = 0;
                    continue;
                }
                let account_key = peek_account_key();
                let session_gen = crate::stores::auth_store::session_generation();
                let base_url = state.peek().routstr_base_url.clone();
                if let Ok(status) = routstr::get_lightning_invoice_status_with_base(
                    base_url.as_deref(),
                    &invoice.invoice_id,
                )
                .await
                {
                    if !crate::stores::auth_store::session_current(session_gen) {
                        continue;
                    }
                    if status.status.as_deref() == Some("paid") {
                        clear_pending_routstr_invoice("topup", &account_key).await;
                        clear_pending_recovery_bolt11(&account_key).await;
                        if !crate::stores::auth_store::session_current(session_gen) {
                            continue;
                        }
                        saved_recovery_bolt11.set(None);
                        topup_invoice.set(None);
                        topup_poll_paused.set(false);
                        topup_error.set(None);
                        attempts = 0;
                        last_invoice_id = None;
                        let api_key = state.peek().routstr_api_key.clone();
                        if let Some(key) = api_key.as_deref()
                            && let Ok(result) =
                                routstr::get_balance_with_base(base_url.as_deref(), key).await
                            && crate::stores::auth_store::session_current(session_gen)
                        {
                            balance.set(Some(result));
                        }
                    } else if status.status.as_deref() == Some("expired") {
                        clear_pending_routstr_invoice("topup", &account_key).await;
                        if !crate::stores::auth_store::session_current(session_gen) {
                            continue;
                        }
                        topup_error.set(Some(
                            "Invoice expired. Please create a new invoice.".to_string(),
                        ));
                        topup_invoice.set(None);
                        topup_poll_paused.set(false);
                        attempts = 0;
                        last_invoice_id = None;
                    }
                }
            }
        });
    }

    let active_key = current_api_key.clone();
    let active_balance = balance.read().clone();
    let display_balance_sats = active_balance
        .as_ref()
        .and_then(|b| b.balance_msats.map(|m| m / 1000))
        .unwrap_or(0);
    let display_total_spent_sats = active_balance
        .as_ref()
        .and_then(|b| b.total_spent_msats.map(|m| m / 1000))
        .unwrap_or(0);
    let display_total_requests = active_balance
        .as_ref()
        .and_then(|b| b.total_requests)
        .unwrap_or(0);

    #[cfg(feature = "direct_digital_payments")]
    let topup_invoice_display = topup_invoice.read().clone();
    #[cfg(feature = "direct_digital_payments")]
    let refund_display = refund_result.read().clone();
    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let pending_cashu_display = pending_cashu_token.read().clone();

    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
    let available_mints: Vec<(String, u64)> = {
        nostrblue_core::lifecycle::cashu_ecash_port()
            .map(|p| p.get_mints_with_balances())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, bal)| *bal > 0)
            .collect()
    };

    rsx! {
        div { class: "rounded-xl border border-border bg-card p-6 space-y-6",
            div { class: "flex items-start justify-between gap-4 flex-wrap",
                div {
                    h3 { class: "text-lg font-semibold text-foreground", "Routstr" }
                    {
                        #[cfg(feature = "direct_digital_payments")]
                        const ROUTSTR_SUBTITLE: &str = "Decentralized AI inference marketplace powered by Bitcoin. Supports custom nodes, Tor .onion endpoints, Lightning, and Cashu.";
                        #[cfg(not(feature = "direct_digital_payments"))]
                        const ROUTSTR_SUBTITLE: &str = "Connect your existing Routstr API key (BYOK) and optional custom node endpoint.";
                        rsx! {
                            p { class: "mt-1 text-sm text-muted-foreground", "{ROUTSTR_SUBTITLE}" }
                        }
                    }
                }
                span { class: "inline-flex items-center gap-1.5 rounded-full border border-border bg-background px-2.5 py-1 text-xs font-mono text-muted-foreground",
                    GlobeIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                    "{effective_root}"
                }
            }

            // Custom Node URL + Kind 38421 Decentralized Provider Directory
            div { class: "rounded-xl border border-border bg-background/50 p-4 space-y-3",
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    div {
                        p { class: "text-sm font-medium text-foreground", "Routstr Node Endpoint" }
                        p { class: "text-xs text-muted-foreground",
                            "Use the default node or pick any decentralized Kind 38421 provider (including .onion over native Tor proxy)."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 rounded-lg border border-border bg-card px-3 py-1.5 text-xs font-medium hover:bg-accent transition cursor-pointer",
                        disabled: *nodes_loading.read(),
                        onclick: move |_| {
                            let next_open = !*show_directory.peek();
                            show_directory.set(next_open);
                            if next_open && discovered_nodes.peek().is_empty() {
                                let session_gen = crate::stores::auth_store::session_generation();
                                nodes_loading.set(true);
                                nodes_error.set(None);
                                spawn(async move {
                                    let filter = Filter::new()
                                        .kind(Kind::Custom(ROUTSTR_PROVIDER_ANNOUNCEMENT_KIND))
                                        .limit(40);
                                    let outcome = nostr_client::fetch(filter, nostr_client::FetchProfile::Std).await;
                                    if !crate::stores::auth_store::session_current(session_gen) {
                                        return;
                                    }
                                    match outcome {
                                        Ok(events) => {
                                            let mut by_key = std::collections::BTreeMap::<(String, String), RoutstrNodeListing>::new();
                                            for ev in events {
                                                if let Some(listing) = routstr::parse_routstr_node_event(&ev) {
                                                    let key = (listing.pubkey.clone(), listing.d_tag.clone());
                                                    let replace = by_key
                                                        .get(&key)
                                                        .is_none_or(|prev| listing.created_at > prev.created_at);
                                                    if replace {
                                                        by_key.insert(key, listing);
                                                    }
                                                }
                                            }
                                            let mut list: Vec<RoutstrNodeListing> = by_key.into_values().collect();
                                            list.sort_compact_by_key(|n| std::cmp::Reverse(n.created_at));
                                            discovered_nodes.set(list);
                                        }
                                        Err(e) => nodes_error.set(Some(e.to_string())),
                                    }
                                    nodes_loading.set(false);
                                });
                            }
                        },
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        if *nodes_loading.read() { "Discovering..." } else { "Browse Nodes (Kind 38421)" }
                    }
                }
                div { class: "flex flex-col sm:flex-row gap-2",
                    input {
                        r#type: "text",
                        class: "flex-1 rounded-lg border border-border bg-background px-3 py-2 text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary",
                        placeholder: "https://api.routstr.com (or http://....onion)",
                        value: "{node_url_input}",
                        oninput: move |e| {
                            node_url_input.set(e.value());
                            node_url_error.set(None);
                        },
                    }
                    button {
                        r#type: "button",
                        class: "rounded-lg bg-primary px-3.5 py-2 text-xs font-medium text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            let raw = node_url_input.peek().trim().to_string();
                            if raw.is_empty() {
                                let mut next = state.peek().clone();
                                next.routstr_base_url = None;
                                save.call((next, None));
                                node_url_error.set(None);
                                return;
                            }
                            match routstr::validate_routstr_base_url(&raw) {
                                Ok(normalized) => {
                                    let mut next = state.peek().clone();
                                    next.routstr_base_url = Some(normalized.clone());
                                    node_url_input.set(normalized);
                                    node_url_error.set(None);
                                    save.call((next, None));
                                }
                                Err(err) => node_url_error.set(Some(err)),
                            }
                        },
                        "Save Node"
                    }
                    if current_base_url.is_some() {
                        button {
                            r#type: "button",
                            class: "rounded-lg border border-border px-3 py-2 text-xs text-muted-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                let mut next = state.peek().clone();
                                next.routstr_base_url = None;
                                node_url_input.set(String::new());
                                node_url_error.set(None);
                                save.call((next, None));
                            },
                            "Reset Default"
                        }
                    }
                }
                if let Some(err) = node_url_error.read().as_ref() {
                    p { class: "text-xs text-destructive", "{err}" }
                }

                if *show_directory.read() {
                    div { class: "pt-2 border-t border-border/60 space-y-2",
                        if let Some(err) = nodes_error.read().as_ref() {
                            p { class: "text-xs text-destructive", "{err}" }
                        } else if *nodes_loading.read() {
                            p { class: "text-xs text-muted-foreground", "Querying Nostr relays for Kind 38421 Routstr providers..." }
                        } else if discovered_nodes.read().is_empty() {
                            p { class: "text-xs text-muted-foreground", "No Kind 38421 provider announcements found on connected relays." }
                        } else {
                            div { class: "max-h-64 overflow-y-auto scrollbar-styled space-y-2 pr-1",
                                for node in discovered_nodes.read().iter() {
                                    {
                                        let prefer_onion = platform::http::is_proxy_active() && node.endpoints.is_empty();
                                        let endpoint_opt = node.preferred_endpoint(prefer_onion);
                                        let onion_opt = node.onion_endpoints.first().cloned();
                                        let has_onion = !node.onion_endpoints.is_empty();
                                        rsx! {
                                            div {
                                                key: "{node.event_id}",
                                                class: "rounded-lg border border-border bg-card p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2",
                                                div { class: "min-w-0 space-y-0.5",
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        span { class: "text-xs font-semibold text-foreground", "{node.name}" }
                                                        if has_onion {
                                                            span { class: "inline-flex items-center gap-0.5 rounded-full bg-purple-500/15 px-1.5 py-0.5 text-[10px] font-medium text-purple-600 dark:text-purple-300",
                                                                ShieldIcon { class: "w-2.5 h-2.5".to_string() }
                                                                ".onion"
                                                            }
                                                        }
                                                        if !node.mints.is_empty() {
                                                            span { class: "text-[10px] text-muted-foreground", "{node.mints.len()} mint(s)" }
                                                        }
                                                        if !node.models.is_empty() {
                                                            span { class: "text-[10px] text-muted-foreground", "· {node.models.len()} model(s)" }
                                                        }
                                                    }
                                                    if !node.description.is_empty() {
                                                        p { class: "text-[11px] text-muted-foreground line-clamp-1", "{node.description}" }
                                                    }
                                                    if let Some(ref ep) = endpoint_opt {
                                                        p { class: "text-[11px] font-mono text-muted-foreground truncate", "{ep}" }
                                                    }
                                                }
                                                div { class: "flex items-center gap-1.5 shrink-0",
                                                    if let Some(ep) = endpoint_opt {
                                                        button {
                                                            r#type: "button",
                                                            class: "rounded-lg border border-border px-2.5 py-1 text-xs font-medium hover:bg-accent transition cursor-pointer",
                                                            onclick: move |_| {
                                                                match routstr::validate_routstr_base_url(&ep) {
                                                                    Ok(norm) => {
                                                                        let mut next = state.peek().clone();
                                                                        next.routstr_base_url = Some(norm.clone());
                                                                        node_url_input.set(norm);
                                                                        node_url_error.set(None);
                                                                        save.call((next, None));
                                                                    }
                                                                    Err(e) => node_url_error.set(Some(e)),
                                                                }
                                                            },
                                                            "Use"
                                                        }
                                                    }
                                                    if let Some(onion_ep) = onion_opt
                                                        && !node.endpoints.is_empty()
                                                        && platform::http::is_proxy_active()
                                                    {
                                                        button {
                                                            r#type: "button",
                                                            class: "rounded-lg border border-purple-500/30 px-2.5 py-1 text-xs font-medium text-purple-600 dark:text-purple-300 hover:bg-purple-500/10 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                match routstr::validate_routstr_base_url(&onion_ep) {
                                                                    Ok(norm) => {
                                                                        let mut next = state.peek().clone();
                                                                        next.routstr_base_url = Some(norm.clone());
                                                                        node_url_input.set(norm);
                                                                        node_url_error.set(None);
                                                                        save.call((next, None));
                                                                    }
                                                                    Err(e) => node_url_error.set(Some(e)),
                                                                }
                                                            },
                                                            "Use .onion"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Unclaimed Cashu Refund Banner (with 1-click Built-in Wallet Claim)
            {
                #[cfg(feature = "direct_digital_payments")]
                {
                    rsx! {
                        if let Some(result) = refund_display.as_ref()
                            && let Some(token) = result.token.as_ref()
                        {
                            div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-4 space-y-2",
                                p { class: "text-sm font-semibold text-foreground",
                                    "Unclaimed Routstr Cashu Refund Token"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Saved securely on this device until claimed or dismissed."
                                }
                                p { class: "break-all rounded border border-border bg-background p-2 font-mono text-xs text-foreground", "{token}" }
                                div { class: "flex flex-wrap items-center gap-2",
                                    {
                                        #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
                                        {
                                            let token_for_claim = token.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    disabled: *wallet_claim_loading.read(),
                                                    class: "inline-flex items-center gap-1.5 rounded-lg bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-60",
                                                    onclick: move |_| {
                                                        let tok = token_for_claim.clone();
                                                        let account_key = crate::stores::ai_chat_store::current_account_key();
                                                        let session_gen = crate::stores::auth_store::session_generation();
                                                        let toast_api = toast;
                                                        wallet_claim_loading.set(true);
                                                        refund_error.set(None);
                                                        spawn_forever_catch_unwind("routstr_cashu_claim_refund", async move {
                                                            let outcome = match nostrblue_core::lifecycle::cashu_ecash_port() {
                                                                Some(p) => p.receive_tokens(tok).await,
                                                                None => Err("Cashu wallet is not available".to_string()),
                                                            };
                                                            if !crate::stores::auth_store::session_current(session_gen) {
                                                                return;
                                                            }
                                                            match outcome {
                                                                Ok(sats) => {
                                                                    clear_pending_routstr_refund(&account_key).await;
                                                                    if let Ok(mut w) = refund_result.try_write() {
                                                                        *w = None;
                                                                    }
                                                                    let msg = format!("Claimed {sats} sats into your built-in Cashu wallet.");
                                                                    let mounted = cashu_success
                                                                        .try_write()
                                                                        .map(|mut w| *w = Some(msg.clone()))
                                                                        .is_ok();
                                                                    if !mounted {
                                                                        toast_api.success(
                                                                            msg,
                                                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    let msg = format!("Wallet claim failed: {e}");
                                                                    let mounted = refund_error
                                                                        .try_write()
                                                                        .map(|mut w| *w = Some(msg.clone()))
                                                                        .is_ok();
                                                                    if !mounted {
                                                                        toast_api.error(
                                                                            msg,
                                                                            ToastOptions::new().duration(Duration::from_secs(5)),
                                                                        );
                                                                    }
                                                                }
                                                            }
                                                            if let Ok(mut w) = wallet_claim_loading.try_write() {
                                                                *w = false;
                                                            }
                                                        });
                                                    },
                                                    WalletIcon { class: "w-3.5 h-3.5".to_string() }
                                                    if *wallet_claim_loading.read() { "Claiming..." } else { "Claim to Wallet" }
                                                }
                                            }
                                        }
                                        #[cfg(not(all(feature = "cashu", feature = "direct_digital_payments")))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "rounded-lg border border-border bg-background px-3 py-1.5 text-xs font-medium transition hover:bg-accent cursor-pointer",
                                        onclick: move |_| {
                                            let token = refund_result
                                                .peek()
                                                .as_ref()
                                                .and_then(|r| r.token.clone())
                                                .unwrap_or_default();
                                            spawn(async move {
                                                if platform::clipboard::copy_to_clipboard(&token).await.is_ok() {
                                                    refund_copied.set(true);
                                                }
                                            });
                                        },
                                        if *refund_copied.read() { "Copied!" } else { "Copy Token" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "rounded-lg border border-destructive/30 px-3 py-1.5 text-xs text-destructive transition hover:bg-destructive/10 cursor-pointer",
                                        onclick: move |_| {
                                            let account_key = crate::stores::ai_chat_store::current_account_key();
                                            refund_result.set(None);
                                            refund_copied.set(false);
                                            spawn(async move {
                                                clear_pending_routstr_refund(&account_key).await;
                                            });
                                        },
                                        "Dismiss (Saved)"
                                    }
                                    if let Some(sats) = result.sats.or_else(|| result.msats.map(|m| m / 1000)) {
                                        span { class: "text-xs font-medium text-muted-foreground", "{sats} sats" }
                                    }
                                }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "direct_digital_payments"))]
                {
                    rsx! {}
                }
            }

            // Orphaned Pending Cashu Bearer Token Recovery Banner (persisted BEFORE Routstr HTTP call)
            {
                #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
                {
                    rsx! {
                        if let Some(pending) = pending_cashu_display.as_ref()
                            && !*wallet_fund_loading.read()
                        {
                            {
                                let token_for_reclaim = pending.token.clone();
                                let token_for_retry = pending.token.clone();
                                let token_for_copy = pending.token.clone();
                                let pending_purpose = pending.purpose.clone();
                                let purpose_for_retry = pending.purpose.clone();
                                let pending_amount = pending.amount_sats;
                                let pending_base = pending.base_url.clone();
                                let can_retry = (pending_purpose == "create" && active_key.is_none())
                                    || (pending_purpose == "topup" && active_key.is_some());
                                rsx! {
                                    div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-4 space-y-2",
                                        p { class: "text-sm font-semibold text-foreground",
                                            "Unconfirmed Routstr Cashu Token ({pending_amount} sats)"
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "This bearer token was minted for a Routstr {pending_purpose} before confirmation completed. Reclaim it into your wallet, retry sending it to Routstr, or copy it for safekeeping."
                                        }
                                        p { class: "break-all rounded border border-border bg-background p-2 font-mono text-xs text-foreground",
                                            "{pending.token}"
                                        }
                                        if let Some(err) = pending_cashu_error.read().as_ref() {
                                            p { class: "text-xs text-destructive break-all", "{err}" }
                                        }
                                        div { class: "flex flex-wrap items-center gap-2",
                                            button {
                                                r#type: "button",
                                                disabled: *pending_cashu_action_loading.read(),
                                                class: "inline-flex items-center gap-1.5 rounded-lg bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-60",
                                                onclick: move |_| {
                                                    let tok = token_for_reclaim.clone();
                                                    let account_key = crate::stores::ai_chat_store::current_account_key();
                                                    let session_gen = crate::stores::auth_store::session_generation();
                                                    let toast_api = toast;
                                                    pending_cashu_action_loading.set(true);
                                                    pending_cashu_error.set(None);
                                                    spawn_forever_catch_unwind("routstr_cashu_reclaim_pending", async move {
                                                        let outcome = match nostrblue_core::lifecycle::cashu_ecash_port() {
                                                            Some(p) => p.receive_tokens(tok).await,
                                                            None => Err("Cashu wallet is not available".to_string()),
                                                        };
                                                        if !crate::stores::auth_store::session_current(session_gen) {
                                                            return;
                                                        }
                                                        match outcome {
                                                            Ok(sats) => {
                                                                clear_pending_cashu_token(&account_key).await;
                                                                if let Ok(mut w) = pending_cashu_token.try_write() {
                                                                    *w = None;
                                                                }
                                                                let msg = format!("Reclaimed {sats} sats back into your built-in Cashu wallet.");
                                                                let mounted = cashu_success
                                                                    .try_write()
                                                                    .map(|mut w| *w = Some(msg.clone()))
                                                                    .is_ok();
                                                                if !mounted {
                                                                    toast_api.success(
                                                                        msg,
                                                                        ToastOptions::new().duration(Duration::from_secs(4)),
                                                                    );
                                                                }
                                                            }
                                                            Err(e) => {
                                                                let msg = format!("Reclaim failed: {e}");
                                                                let mounted = pending_cashu_error
                                                                    .try_write()
                                                                    .map(|mut w| *w = Some(msg.clone()))
                                                                    .is_ok();
                                                                if !mounted {
                                                                    toast_api.error(
                                                                        msg,
                                                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                                                    );
                                                                }
                                                            }
                                                        }
                                                        if let Ok(mut w) = pending_cashu_action_loading.try_write() {
                                                            *w = false;
                                                        }
                                                    });
                                                },
                                                WalletIcon { class: "w-3.5 h-3.5".to_string() }
                                                if *pending_cashu_action_loading.read() { "Working..." } else { "Reclaim to Wallet" }
                                            }
                                            if can_retry {
                                                button {
                                                    r#type: "button",
                                                    disabled: *pending_cashu_action_loading.read(),
                                                    class: "rounded-lg border border-border bg-background px-3 py-1.5 text-xs font-medium transition hover:bg-accent cursor-pointer disabled:opacity-60",
                                                    onclick: move |_| {
                                                        let tok = token_for_retry.clone();
                                                        let purpose = purpose_for_retry.clone();
                                                        let base_url = pending_base
                                                            .clone()
                                                            .or_else(|| state.peek().routstr_base_url.clone());
                                                        let api_key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                                        let account_key = crate::stores::ai_chat_store::current_account_key();
                                                        let session_gen = crate::stores::auth_store::session_generation();
                                                        let toast_api = toast;
                                                        pending_cashu_action_loading.set(true);
                                                        pending_cashu_error.set(None);
                                                        spawn_forever_catch_unwind("routstr_cashu_retry_pending", async move {
                                                            if purpose == "create" {
                                                                let outcome = routstr::create_key_from_cashu_with_base(
                                                                    base_url.as_deref(),
                                                                    &tok,
                                                                )
                                                                .await;
                                                                if !crate::stores::auth_store::session_current(session_gen) {
                                                                    return;
                                                                }
                                                                match outcome {
                                                                    Ok(new_key) => {
                                                                        clear_pending_cashu_token(&account_key).await;
                                                                        if let Ok(mut w) = pending_cashu_token.try_write() {
                                                                            *w = None;
                                                                        }
                                                                        if let Ok(current_state) = state.try_peek().map(|s| s.clone()) {
                                                                            let mut next = current_state;
                                                                            next.routstr_api_key = Some(new_key);
                                                                            save.call((next, None));
                                                                        } else {
                                                                            persist_routstr_api_key_detached(new_key, base_url, session_gen).await;
                                                                            toast_api.success(
                                                                                "Routstr API key created from saved Cashu token.".to_string(),
                                                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                                                            );
                                                                        }
                                                                    }
                                                                    Err(err) => {
                                                                        let msg = format!("Retry failed: {err}");
                                                                        let mounted = pending_cashu_error
                                                                            .try_write()
                                                                            .map(|mut w| *w = Some(msg.clone()))
                                                                            .is_ok();
                                                                        if !mounted {
                                                                            toast_api.error(
                                                                                msg,
                                                                                ToastOptions::new().duration(Duration::from_secs(5)),
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                            } else {
                                                                let outcome = routstr::topup_with_cashu_with_base(
                                                                    base_url.as_deref(),
                                                                    &api_key,
                                                                    &tok,
                                                                )
                                                                .await;
                                                                if !crate::stores::auth_store::session_current(session_gen) {
                                                                    return;
                                                                }
                                                                match outcome {
                                                                    Ok(res) => {
                                                                        clear_pending_cashu_token(&account_key).await;
                                                                        if let Ok(mut w) = pending_cashu_token.try_write() {
                                                                            *w = None;
                                                                        }
                                                                        let sats = res.msats.map(|m| m / 1000).unwrap_or(pending_amount);
                                                                        let msg = format!("Added {sats} sats from saved Cashu token.");
                                                                        let mounted = cashu_success
                                                                            .try_write()
                                                                            .map(|mut w| *w = Some(msg.clone()))
                                                                            .is_ok();
                                                                        if mounted {
                                                                            load_routstr_balance(
                                                                                balance,
                                                                                balance_loading,
                                                                                balance_error,
                                                                                base_url,
                                                                                api_key,
                                                                                None,
                                                                            );
                                                                        } else {
                                                                            toast_api.success(
                                                                                msg,
                                                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                                                            );
                                                                        }
                                                                    }
                                                                    Err(err) => {
                                                                        let msg = format!("Retry failed: {err}");
                                                                        let mounted = pending_cashu_error
                                                                            .try_write()
                                                                            .map(|mut w| *w = Some(msg.clone()))
                                                                            .is_ok();
                                                                        if !mounted {
                                                                            toast_api.error(
                                                                                msg,
                                                                                ToastOptions::new().duration(Duration::from_secs(5)),
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            if let Ok(mut w) = pending_cashu_action_loading.try_write() {
                                                                *w = false;
                                                            }
                                                        });
                                                    },
                                                    "Retry Routstr"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-border bg-background px-3 py-1.5 text-xs font-medium transition hover:bg-accent cursor-pointer",
                                                onclick: move |_| {
                                                    let tok = token_for_copy.clone();
                                                    spawn(async move {
                                                        if platform::clipboard::copy_to_clipboard(&tok).await.is_ok() {
                                                            pending_cashu_copied.set(true);
                                                        }
                                                    });
                                                },
                                                if *pending_cashu_copied.read() { "Copied!" } else { "Copy Token" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-destructive/30 px-3 py-1.5 text-xs text-destructive transition hover:bg-destructive/10 cursor-pointer",
                                                onclick: move |_| {
                                                    let account_key = crate::stores::ai_chat_store::current_account_key();
                                                    pending_cashu_token.set(None);
                                                    pending_cashu_copied.set(false);
                                                    pending_cashu_error.set(None);
                                                    spawn(async move {
                                                        clear_pending_cashu_token(&account_key).await;
                                                    });
                                                },
                                                "Dismiss (Saved)"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                #[cfg(not(all(feature = "cashu", feature = "direct_digital_payments")))]
                {
                    rsx! {}
                }
            }

            if active_key.is_none() {
                div { class: "space-y-4",
                    div { class: "space-y-3",
                        {
                            #[cfg(feature = "direct_digital_payments")]
                            const KEY_INPUT_LABEL: &str = "API Key or Cashu Token";
                            #[cfg(not(feature = "direct_digital_payments"))]
                            const KEY_INPUT_LABEL: &str = "Routstr API Key";
                            #[cfg(feature = "direct_digital_payments")]
                            const KEY_INPUT_PLACEHOLDER: &str = "sk-... or cashuA...";
                            #[cfg(not(feature = "direct_digital_payments"))]
                            const KEY_INPUT_PLACEHOLDER: &str = "sk-...";
                            #[cfg(feature = "direct_digital_payments")]
                            const KEY_INPUT_EMPTY_ERR: &str = "Please enter an API key or Cashu token";
                            #[cfg(not(feature = "direct_digital_payments"))]
                            const KEY_INPUT_EMPTY_ERR: &str = "Please enter an API key";
                            rsx! {
                                label { class: "text-sm font-medium text-foreground", "{KEY_INPUT_LABEL}" }
                                input {
                                    r#type: "text",
                                    class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary",
                                    placeholder: KEY_INPUT_PLACEHOLDER,
                                    value: "{api_key_input}",
                                    oninput: move |e| {
                                        api_key_input.set(e.value());
                                        key_error.set(None);
                                    },
                                }
                                if let Some(err) = key_error.read().as_ref() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                                button {
                                    r#type: "button",
                                    class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60 cursor-pointer",
                                    disabled: *key_saving.read() || api_key_input.read().trim().is_empty(),
                                    onclick: move |_| {
                                        let input = api_key_input.peek().trim().to_string();
                                        if input.is_empty() {
                                            key_error.set(Some(KEY_INPUT_EMPTY_ERR.to_string()));
                                            return;
                                        }
                                        let stamp = key_save_guard.bump();
                                        let session_gen = crate::stores::auth_store::session_generation();
                                        key_saving.set(true);
                                        key_error.set(None);
                                        let base_url = state.peek().routstr_base_url.clone();
                                        spawn(async move {
                                            #[cfg(feature = "direct_digital_payments")]
                                            let final_key = if input.starts_with("cashu") {
                                                match routstr::create_key_from_cashu_with_base(
                                                    base_url.as_deref(),
                                                    &input,
                                                )
                                                .await
                                                {
                                                    Ok(key) => key,
                                                    Err(err) => {
                                                        if !key_save_guard.is_stale(stamp)
                                                            && crate::stores::auth_store::session_current(session_gen)
                                                        {
                                                            key_error.set(Some(err));
                                                            key_saving.set(false);
                                                        }
                                                        return;
                                                    }
                                                }
                                            } else {
                                                input
                                            };
                                            #[cfg(not(feature = "direct_digital_payments"))]
                                            let final_key = {
                                                let _ = base_url;
                                                input
                                            };
                                            if key_save_guard.is_stale(stamp)
                                                || !crate::stores::auth_store::session_current(session_gen)
                                            {
                                                return;
                                            }
                                            let mut next_state = state.peek().clone();
                                            next_state.routstr_api_key = Some(final_key);
                                            save.call((next_state, None));
                                            api_key_input.set(String::new());
                                            key_saving.set(false);
                                        });
                                    },
                                    if *key_saving.read() { "Saving..." } else { "Save Key" }
                                }
                            }
                        }
                    }

                    // 1-Click Create Key from Built-In Cashu Wallet
                    {
                        #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
                        {
                            if !available_mints.is_empty() {
                                let default_mint = if wallet_selected_mint.read().is_empty() {
                                    available_mints[0].0.clone()
                                } else {
                                    wallet_selected_mint.read().clone()
                                };
                                rsx! {
                                    div { class: "rounded-lg border border-border p-4 space-y-3",
                                        div { class: "flex items-center gap-2",
                                            WalletIcon { class: "w-4 h-4 text-primary".to_string() }
                                            p { class: "text-sm font-medium text-foreground", "1-Click Create from Built-In Cashu Wallet" }
                                        }
                                        div { class: "flex flex-col sm:flex-row gap-2",
                                            select {
                                                class: "flex-1 rounded-lg border border-border bg-background px-3 py-2 text-xs text-foreground",
                                                value: "{default_mint}",
                                                onchange: move |e| wallet_selected_mint.set(e.value()),
                                                for (mint_url, bal) in available_mints.iter() {
                                                    option {
                                                        key: "{mint_url}",
                                                        value: "{mint_url}",
                                                        selected: *mint_url == default_mint,
                                                        "{mint_url} ({bal} sats)"
                                                    }
                                                }
                                            }
                                            input {
                                                r#type: "number",
                                                class: "w-28 rounded-lg border border-border bg-background px-3 py-2 text-xs text-foreground",
                                                value: "{wallet_fund_sats}",
                                                oninput: move |e| wallet_fund_sats.set(e.value()),
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: *wallet_fund_loading.read(),
                                                class: "rounded-lg bg-primary px-3.5 py-2 text-xs font-semibold text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-60",
                                                onclick: move |_| {
                                                    let amount = match wallet_fund_sats.read().trim().parse::<u64>() {
                                                        Ok(a) if a > 0 => a,
                                                        _ => {
                                                            key_error.set(Some("Enter a valid sats amount".to_string()));
                                                            return;
                                                        }
                                                    };
                                                    let account_key = crate::stores::ai_chat_store::current_account_key();
                                                    if load_pending_cashu_token(&account_key).is_some() {
                                                        key_error.set(Some(
                                                            "Resolve your saved unconfirmed Cashu token above before minting a new one."
                                                                .to_string(),
                                                        ));
                                                        return;
                                                    }
                                                    let mint = default_mint.clone();
                                                    let base_url = state.peek().routstr_base_url.clone();
                                                    let session_gen = crate::stores::auth_store::session_generation();
                                                    let toast_api = toast;
                                                    wallet_fund_loading.set(true);
                                                    key_error.set(None);
                                                    spawn_forever_catch_unwind("routstr_cashu_create_key", async move {
                                                        let send_outcome = match nostrblue_core::lifecycle::cashu_ecash_port() {
                                                            Some(p) => p.send_tokens(mint, amount).await,
                                                            None => Err("Cashu wallet is not available".to_string()),
                                                        };
                                                        match send_outcome {
                                                            Ok(token) => {
                                                                // Persist bearer token to secure storage BEFORE sending
                                                                // the HTTP request so closing the panel or network errors
                                                                // can never lose minted ecash.
                                                                let record = PersistedPendingCashuToken {
                                                                    token: token.clone(),
                                                                    amount_sats: amount,
                                                                    purpose: "create".to_string(),
                                                                    base_url: base_url.clone(),
                                                                    saved_at_ms: platform::timestamp::now_millis(),
                                                                };
                                                                save_pending_cashu_token(&account_key, &record).await;
                                                                if crate::stores::auth_store::session_current(session_gen)
                                                                    && let Ok(mut w) = pending_cashu_token.try_write()
                                                                {
                                                                    *w = Some(record);
                                                                }
                                                                let create_outcome = routstr::create_key_from_cashu_with_base(
                                                                    base_url.as_deref(),
                                                                    &token,
                                                                )
                                                                .await;
                                                                if !crate::stores::auth_store::session_current(session_gen) {
                                                                    return;
                                                                }
                                                                match create_outcome {
                                                                    Ok(new_key) => {
                                                                        clear_pending_cashu_token(&account_key).await;
                                                                        if let Ok(mut w) = pending_cashu_token.try_write() {
                                                                            *w = None;
                                                                        }
                                                                        if let Ok(current_state) = state.try_peek().map(|s| s.clone()) {
                                                                            let mut next = current_state;
                                                                            next.routstr_api_key = Some(new_key);
                                                                            save.call((next, None));
                                                                        } else {
                                                                            persist_routstr_api_key_detached(new_key, base_url, session_gen).await;
                                                                            toast_api.success(
                                                                                format!("Created Routstr API key funded with {amount} sats."),
                                                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                                                            );
                                                                        }
                                                                    }
                                                                    Err(err) => {
                                                                        let msg = format!(
                                                                            "Routstr rejected token ({err}). Your Cashu token is saved above so you can reclaim or retry it."
                                                                        );
                                                                        let mounted = key_error
                                                                            .try_write()
                                                                            .map(|mut w| *w = Some(msg.clone()))
                                                                            .is_ok();
                                                                        if !mounted {
                                                                            toast_api.error(
                                                                                msg,
                                                                                ToastOptions::new().duration(Duration::from_secs(6)),
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            Err(err) => {
                                                                if crate::stores::auth_store::session_current(session_gen) {
                                                                    let mounted = key_error
                                                                        .try_write()
                                                                        .map(|mut w| *w = Some(err.clone()))
                                                                        .is_ok();
                                                                    if !mounted {
                                                                        toast_api.error(
                                                                            format!("Cashu send failed: {err}"),
                                                                            ToastOptions::new().duration(Duration::from_secs(5)),
                                                                        );
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        if crate::stores::auth_store::session_current(session_gen)
                                                            && let Ok(mut w) = wallet_fund_loading.try_write()
                                                        {
                                                            *w = false;
                                                        }
                                                    });
                                                },
                                                if *wallet_fund_loading.read() { "Funding..." } else { "Fund & Create Key" }
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        #[cfg(not(all(feature = "cashu", feature = "direct_digital_payments")))]
                        {
                            rsx! {}
                        }
                    }

                    // Key Recovery via POST /lightning/recover (requires paid BOLT11 invoice)
                    {
                        #[cfg(feature = "direct_digital_payments")]
                        {
                            let saved_bolt11 = saved_recovery_bolt11.read().clone();
                            rsx! {
                                details { class: "rounded-lg border border-border p-3 text-xs space-y-2",
                                    summary { class: "cursor-pointer font-medium text-muted-foreground hover:text-foreground inline-flex items-center gap-1.5",
                                        KeyIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Lost your key? Recover from Paid BOLT11 Invoice"
                                    }
                                    if let Some(ref saved) = saved_bolt11 {
                                        {
                                            let saved_for_fill = saved.clone();
                                            rsx! {
                                                div { class: "mt-2 rounded border border-amber-500/30 bg-amber-500/10 p-2 flex flex-wrap items-center justify-between gap-2",
                                                    span { class: "text-[11px] text-foreground",
                                                        "A pending Lightning invoice from this device is saved for recovery."
                                                    }
                                                    div { class: "flex items-center gap-1.5",
                                                        button {
                                                            r#type: "button",
                                                            class: "rounded border border-border bg-background px-2 py-0.5 text-[11px] hover:bg-accent transition cursor-pointer",
                                                            onclick: move |_| {
                                                                recover_bolt11_input.set(saved_for_fill.clone());
                                                                recover_error.set(None);
                                                            },
                                                            "Use Saved BOLT11"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "rounded border border-destructive/30 px-2 py-0.5 text-[11px] text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                                                saved_recovery_bolt11.set(None);
                                                                spawn(async move {
                                                                    clear_pending_recovery_bolt11(&account_key).await;
                                                                });
                                                            },
                                                            "Dismiss"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "pt-2 flex flex-col sm:flex-row gap-2",
                                        input {
                                            r#type: "text",
                                            class: "flex-1 rounded-lg border border-border bg-background px-3 py-1.5 text-xs font-mono",
                                            placeholder: "lnbc... (paid BOLT11 Lightning invoice)",
                                            value: "{recover_bolt11_input}",
                                            oninput: move |e| {
                                                recover_bolt11_input.set(e.value());
                                                recover_error.set(None);
                                                recover_success.set(None);
                                            },
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *recover_loading.read() || recover_bolt11_input.read().trim().is_empty(),
                                            class: "rounded-lg border border-border px-3 py-1.5 text-xs font-medium hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let bolt11 = recover_bolt11_input.peek().trim().to_string();
                                                let base = state.peek().routstr_base_url.clone();
                                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                                let session_gen = crate::stores::auth_store::session_generation();
                                                let toast_api = toast;
                                                recover_loading.set(true);
                                                recover_error.set(None);
                                                recover_success.set(None);
                                                spawn_forever_catch_unwind("routstr_lightning_recover", async move {
                                                    let outcome = routstr::recover_lightning_key(base.as_deref(), &bolt11).await;
                                                    if !crate::stores::auth_store::session_current(session_gen) {
                                                        return;
                                                    }
                                                    match outcome {
                                                        Ok(status) => {
                                                            if let Some(recovered_key) = status.api_key {
                                                                clear_pending_recovery_bolt11(&account_key).await;
                                                                clear_pending_routstr_invoice("create", &account_key).await;
                                                                if let Ok(mut w) = saved_recovery_bolt11.try_write() {
                                                                    *w = None;
                                                                }
                                                                if let Ok(mut w) = recover_bolt11_input.try_write() {
                                                                    w.clear();
                                                                }
                                                                if let Ok(current_state) = state.try_peek().map(|s| s.clone()) {
                                                                    let mut next = current_state;
                                                                    next.routstr_api_key = Some(recovered_key);
                                                                    save.call((next, None));
                                                                    if let Ok(mut w) = recover_success.try_write() {
                                                                        *w = Some("Recovered Routstr API key!".to_string());
                                                                    }
                                                                } else {
                                                                    persist_routstr_api_key_detached(recovered_key, base, session_gen).await;
                                                                    toast_api.success(
                                                                        "Recovered Routstr API key!".to_string(),
                                                                        ToastOptions::new().duration(Duration::from_secs(4)),
                                                                    );
                                                                }
                                                            } else if let Ok(mut w) = recover_error.try_write() {
                                                                *w = Some("Node returned no API key for that BOLT11 invoice.".to_string());
                                                            }
                                                        }
                                                        Err(err) => {
                                                            let mounted = recover_error
                                                                .try_write()
                                                                .map(|mut w| *w = Some(err.clone()))
                                                                .is_ok();
                                                            if !mounted {
                                                                toast_api.error(
                                                                    format!("Routstr recovery failed: {err}"),
                                                                    ToastOptions::new().duration(Duration::from_secs(5)),
                                                                );
                                                            }
                                                        }
                                                    }
                                                    if let Ok(mut w) = recover_loading.try_write() {
                                                        *w = false;
                                                    }
                                                });
                                            },
                                            if *recover_loading.read() { "Recovering..." } else { "Recover Key" }
                                        }
                                    }
                                    if let Some(err) = recover_error.read().as_ref() {
                                        p { class: "text-xs text-destructive", "{err}" }
                                    }
                                    if let Some(msg) = recover_success.read().as_ref() {
                                        p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{msg}" }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "direct_digital_payments"))]
                        {
                            rsx! {}
                        }
                    }
                }
            } else {
                div { class: "space-y-4",
                    // Balance card + usage history toggle
                    div { class: "rounded-lg border border-border p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div {
                                p { class: "text-sm text-muted-foreground", "Balance" }
                                p { class: "text-2xl font-bold text-foreground",
                                    "{display_balance_sats}"
                                    span { class: "ml-1 text-sm font-normal text-muted-foreground", "sats" }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "rounded-lg border border-border px-3 py-1.5 text-xs transition hover:bg-accent cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*show_history.peek();
                                        show_history.set(next);
                                        if next {
                                            let key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                            let base = state.peek().routstr_base_url.clone();
                                            let stamp = history_guard.bump();
                                            let session_gen = crate::stores::auth_store::session_generation();
                                            history_loading.set(true);
                                            history_error.set(None);
                                            spawn(async move {
                                                let outcome = routstr::get_balance_history(base.as_deref(), &key).await;
                                                if history_guard.is_stale(stamp)
                                                    || !crate::stores::auth_store::session_current(session_gen)
                                                {
                                                    return;
                                                }
                                                match outcome {
                                                    Ok(entries) => history_entries.set(entries),
                                                    Err(err) => history_error.set(Some(err)),
                                                }
                                                history_loading.set(false);
                                            });
                                        }
                                    },
                                    if *show_history.read() { "Hide History" } else { "Usage History" }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 rounded-lg border border-border px-3 py-1.5 text-xs transition hover:bg-accent disabled:opacity-60 cursor-pointer",
                                    disabled: *balance_loading.read(),
                                    onclick: move |_| {
                                        let key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                        let base = state.peek().routstr_base_url.clone();
                                        let stamp = request_generation.bump();
                                        load_routstr_balance(
                                            balance,
                                            balance_loading,
                                            balance_error,
                                            base,
                                            key,
                                            Some((request_generation, stamp)),
                                        );
                                    },
                                    RefreshIcon { class: if *balance_loading.read() { "w-3 h-3 animate-spin".to_string() } else { "w-3 h-3".to_string() } }
                                    "Refresh"
                                }
                            }
                        }
                        if display_total_requests > 0 || display_total_spent_sats > 0 {
                            div { class: "flex gap-4 text-xs text-muted-foreground",
                                span { "{display_total_requests} requests" }
                                span { "{display_total_spent_sats} sats spent" }
                            }
                        }
                        if let Some(err) = balance_error.read().as_ref() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        if *show_history.read() {
                            div { class: "pt-2 border-t border-border/60 space-y-1.5",
                                if *history_loading.read() {
                                    p { class: "text-xs text-muted-foreground", "Loading balance history..." }
                                } else if let Some(err) = history_error.read().as_ref() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                } else if history_entries.read().is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No balance history returned by this node." }
                                } else {
                                    div { class: "max-h-48 overflow-y-auto scrollbar-styled divide-y divide-border/50",
                                        for item in history_entries.read().iter().take(25) {
                                            div {
                                                key: "{item.id}",
                                                class: "py-1.5 flex items-center justify-between gap-2 text-xs",
                                                div { class: "min-w-0",
                                                    span { class: "font-medium text-foreground", "{item.entry_type}" }
                                                    if let Some(ref model) = item.model {
                                                        span { class: "ml-1.5 font-mono text-[11px] text-muted-foreground truncate", "{model}" }
                                                    }
                                                }
                                                if let Some(msats) = item.amount_msats {
                                                    span { class: "font-mono text-muted-foreground shrink-0",
                                                        "{routstr::format_history_amount_msats(msats)}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Top up via Lightning / Cashu & Withdraw (disabled in Play Store BYOK builds)
                    {
                        #[cfg(feature = "direct_digital_payments")]
                        {
                            rsx! {
                                // 1-Click Top-Up from Built-In Cashu Wallet
                                {
                                    #[cfg(all(feature = "cashu", feature = "direct_digital_payments"))]
                                    {
                                        if !available_mints.is_empty() {
                                            let default_mint = if wallet_selected_mint.read().is_empty() {
                                                available_mints[0].0.clone()
                                            } else {
                                                wallet_selected_mint.read().clone()
                                            };
                                            rsx! {
                                                div { class: "rounded-lg border border-border p-4 space-y-3",
                                                    div { class: "flex items-center gap-2",
                                                        WalletIcon { class: "w-4 h-4 text-primary".to_string() }
                                                        p { class: "text-sm font-medium text-foreground", "1-Click Top Up from Cashu Wallet" }
                                                    }
                                                    div { class: "flex flex-col sm:flex-row gap-2",
                                                        select {
                                                            class: "flex-1 rounded-lg border border-border bg-background px-3 py-2 text-xs text-foreground",
                                                            value: "{default_mint}",
                                                            onchange: move |e| wallet_selected_mint.set(e.value()),
                                                            for (mint_url, bal) in available_mints.iter() {
                                                                option {
                                                                    key: "top-{mint_url}",
                                                                    value: "{mint_url}",
                                                                    selected: *mint_url == default_mint,
                                                                    "{mint_url} ({bal} sats)"
                                                                }
                                                            }
                                                        }
                                                        input {
                                                            r#type: "number",
                                                            class: "w-28 rounded-lg border border-border bg-background px-3 py-2 text-xs text-foreground",
                                                            value: "{wallet_fund_sats}",
                                                            oninput: move |e| wallet_fund_sats.set(e.value()),
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: *wallet_fund_loading.read(),
                                                            class: "rounded-lg bg-primary px-3.5 py-2 text-xs font-semibold text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-60",
                                                            onclick: move |_| {
                                                                let amount = match wallet_fund_sats.read().trim().parse::<u64>() {
                                                                    Ok(a) if a > 0 => a,
                                                                    _ => {
                                                                        cashu_error.set(Some("Enter a valid sats amount".to_string()));
                                                                        return;
                                                                    }
                                                                };
                                                                let account_key = crate::stores::ai_chat_store::current_account_key();
                                                                if load_pending_cashu_token(&account_key).is_some() {
                                                                    cashu_error.set(Some(
                                                                        "Resolve your saved unconfirmed Cashu token above before minting a new one."
                                                                            .to_string(),
                                                                    ));
                                                                    return;
                                                                }
                                                                let mint = default_mint.clone();
                                                                let api_key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                                                let base = state.peek().routstr_base_url.clone();
                                                                let session_gen = crate::stores::auth_store::session_generation();
                                                                let toast_api = toast;
                                                                wallet_fund_loading.set(true);
                                                                cashu_error.set(None);
                                                                cashu_success.set(None);
                                                                spawn_forever_catch_unwind("routstr_cashu_topup", async move {
                                                                    let send_outcome = match nostrblue_core::lifecycle::cashu_ecash_port() {
                                                                        Some(p) => p.send_tokens(mint, amount).await,
                                                                        None => Err("Cashu wallet is not available".to_string()),
                                                                    };
                                                                    match send_outcome {
                                                                        Ok(token) => {
                                                                            // Persist bearer token BEFORE calling Routstr HTTP endpoint
                                                                            // so unmount or network errors never lose ecash.
                                                                            let record = PersistedPendingCashuToken {
                                                                                token: token.clone(),
                                                                                amount_sats: amount,
                                                                                purpose: "topup".to_string(),
                                                                                base_url: base.clone(),
                                                                                saved_at_ms: platform::timestamp::now_millis(),
                                                                            };
                                                                            save_pending_cashu_token(&account_key, &record).await;
                                                                            if crate::stores::auth_store::session_current(session_gen)
                                                                                && let Ok(mut w) = pending_cashu_token.try_write()
                                                                            {
                                                                                *w = Some(record);
                                                                            }
                                                                            let topup_outcome = routstr::topup_with_cashu_with_base(
                                                                                base.as_deref(),
                                                                                &api_key,
                                                                                &token,
                                                                            )
                                                                            .await;
                                                                            if !crate::stores::auth_store::session_current(session_gen) {
                                                                                return;
                                                                            }
                                                                            match topup_outcome {
                                                                                Ok(res) => {
                                                                                    clear_pending_cashu_token(&account_key).await;
                                                                                    if let Ok(mut w) = pending_cashu_token.try_write() {
                                                                                        *w = None;
                                                                                    }
                                                                                    let sats = res.msats.map(|m| m / 1000).unwrap_or(amount);
                                                                                    let msg = format!("Added {sats} sats from built-in Cashu wallet.");
                                                                                    let mounted = cashu_success
                                                                                        .try_write()
                                                                                        .map(|mut w| *w = Some(msg.clone()))
                                                                                        .is_ok();
                                                                                    if mounted {
                                                                                        load_routstr_balance(
                                                                                            balance,
                                                                                            balance_loading,
                                                                                            balance_error,
                                                                                            base,
                                                                                            api_key,
                                                                                            None,
                                                                                        );
                                                                                    } else {
                                                                                        toast_api.success(
                                                                                            msg,
                                                                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                                                                        );
                                                                                    }
                                                                                }
                                                                                Err(err) => {
                                                                                    let msg = format!(
                                                                                        "Top-up failed ({err}). Your Cashu token is saved above so you can reclaim or retry it."
                                                                                    );
                                                                                    let mounted = cashu_error
                                                                                        .try_write()
                                                                                        .map(|mut w| *w = Some(msg.clone()))
                                                                                        .is_ok();
                                                                                    if !mounted {
                                                                                        toast_api.error(
                                                                                            msg,
                                                                                            ToastOptions::new().duration(Duration::from_secs(6)),
                                                                                        );
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        Err(err) => {
                                                                            if crate::stores::auth_store::session_current(session_gen) {
                                                                                let mounted = cashu_error
                                                                                    .try_write()
                                                                                    .map(|mut w| *w = Some(err.clone()))
                                                                                    .is_ok();
                                                                                if !mounted {
                                                                                    toast_api.error(
                                                                                        format!("Cashu send failed: {err}"),
                                                                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                                                                    );
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                    if crate::stores::auth_store::session_current(session_gen)
                                                                        && let Ok(mut w) = wallet_fund_loading.try_write()
                                                                    {
                                                                        *w = false;
                                                                    }
                                                                });
                                                            },
                                                            if *wallet_fund_loading.read() { "Sending..." } else { "Top Up" }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    #[cfg(not(all(feature = "cashu", feature = "direct_digital_payments")))]
                                    {
                                        rsx! {}
                                    }
                                }

                                div { class: "rounded-lg border border-border p-4 space-y-3",
                                    p { class: "text-sm font-medium text-foreground", "Top Up via Lightning" }
                                    div { class: "flex gap-2",
                                        input {
                                            r#type: "number",
                                            class: "w-32 rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary",
                                            placeholder: "sats",
                                            value: "{topup_amount}",
                                            oninput: move |e| topup_amount.set(e.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60 cursor-pointer",
                                            disabled: *topup_loading.read(),
                                            onclick: move |_| {
                                                let amount = match topup_amount.peek().trim().parse::<u64>() {
                                                    Ok(a) if a > 0 => a,
                                                    _ => {
                                                        topup_error.set(Some("Enter a valid amount in sats".to_string()));
                                                        return;
                                                    }
                                                };
                                                let api_key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                                let base = state.peek().routstr_base_url.clone();
                                                let account_key = peek_account_key();
                                                let session_gen = crate::stores::auth_store::session_generation();
                                                topup_error.set(None);
                                                topup_loading.set(true);
                                                spawn(async move {
                                                    match routstr::create_lightning_invoice_with_base(
                                                        base.as_deref(),
                                                        amount,
                                                        "topup",
                                                        Some(&api_key),
                                                    )
                                                    .await
                                                    {
                                                        Ok(invoice) => {
                                                            save_pending_routstr_invoice("topup", &account_key, &invoice).await;
                                                            if !crate::stores::auth_store::session_current(session_gen) {
                                                                return;
                                                            }
                                                            if let Some(ref bolt11) = invoice.bolt11 {
                                                                saved_recovery_bolt11.set(Some(bolt11.clone()));
                                                            }
                                                            topup_poll_paused.set(false);
                                                            topup_invoice.set(Some(invoice));
                                                        }
                                                        Err(err) => {
                                                            if crate::stores::auth_store::session_current(session_gen) {
                                                                topup_error.set(Some(err));
                                                            }
                                                        }
                                                    }
                                                    if crate::stores::auth_store::session_current(session_gen) {
                                                        topup_loading.set(false);
                                                    }
                                                });
                                            },
                                            if *topup_loading.read() { "Creating..." } else { "Create Invoice" }
                                        }
                                    }
                                    if let Some(err) = topup_error.read().as_ref() {
                                        p { class: "text-xs text-destructive", "{err}" }
                                    }
                                    if let Some(invoice) = topup_invoice_display.as_ref() {
                                        if let Some(bolt11) = invoice.bolt11.as_deref() {
                                            LightningInvoicePanel {
                                                invoice: bolt11.trim().to_uppercase(),
                                                expected_sats: invoice.amount_sats,
                                            }
                                            p { class: "text-xs text-muted-foreground", "Pay the invoice to add funds" }
                                        }
                                        div { class: "flex flex-wrap gap-2",
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-border px-3 py-1.5 text-xs transition hover:bg-accent disabled:opacity-60 cursor-pointer",
                                                disabled: *topup_checking.read(),
                                                onclick: move |_| {
                                                    let Some(inv) = topup_invoice.peek().clone() else {
                                                        return;
                                                    };
                                                    let account_key = peek_account_key();
                                                    let base = state.peek().routstr_base_url.clone();
                                                    let session_gen = crate::stores::auth_store::session_generation();
                                                    topup_checking.set(true);
                                                    topup_error.set(None);
                                                    spawn(async move {
                                                        match routstr::get_lightning_invoice_status_with_base(
                                                            base.as_deref(),
                                                            &inv.invoice_id,
                                                        )
                                                        .await
                                                        {
                                                            Ok(status) => {
                                                                if !crate::stores::auth_store::session_current(session_gen) {
                                                                    return;
                                                                }
                                                                if status.status.as_deref() == Some("paid") {
                                                                    clear_pending_routstr_invoice("topup", &account_key).await;
                                                                    clear_pending_recovery_bolt11(&account_key).await;
                                                                    if !crate::stores::auth_store::session_current(session_gen) {
                                                                        return;
                                                                    }
                                                                    saved_recovery_bolt11.set(None);
                                                                    topup_invoice.set(None);
                                                                    topup_poll_paused.set(false);
                                                                    let api_key = state.peek().routstr_api_key.clone();
                                                                    if let Some(key) = api_key.as_deref()
                                                                        && let Ok(result) = routstr::get_balance_with_base(base.as_deref(), key).await
                                                                        && crate::stores::auth_store::session_current(session_gen)
                                                                    {
                                                                        balance.set(Some(result));
                                                                    }
                                                                } else if status.status.as_deref() == Some("expired") {
                                                                    clear_pending_routstr_invoice("topup", &account_key).await;
                                                                    if !crate::stores::auth_store::session_current(session_gen) {
                                                                        return;
                                                                    }
                                                                    topup_invoice.set(None);
                                                                    topup_poll_paused.set(false);
                                                                    topup_error.set(Some("Invoice expired. Please create a new invoice.".to_string()));
                                                                } else {
                                                                    topup_poll_paused.set(false);
                                                                    topup_error.set(Some("Invoice is still pending payment.".to_string()));
                                                                }
                                                            }
                                                            Err(err) => {
                                                                if crate::stores::auth_store::session_current(session_gen) {
                                                                    topup_error.set(Some(err));
                                                                }
                                                            }
                                                        }
                                                        if crate::stores::auth_store::session_current(session_gen) {
                                                            topup_checking.set(false);
                                                        }
                                                    });
                                                },
                                                if *topup_checking.read() { "Checking..." } else { "Check Payment Status" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "rounded-lg border border-border px-3 py-1.5 text-xs text-muted-foreground transition hover:bg-accent cursor-pointer",
                                                onclick: move |_| {
                                                    let account_key = peek_account_key();
                                                    topup_invoice.set(None);
                                                    topup_poll_paused.set(false);
                                                    topup_error.set(None);
                                                    spawn(async move {
                                                        clear_pending_routstr_invoice("topup", &account_key).await;
                                                    });
                                                },
                                                "Cancel Invoice"
                                            }
                                        }
                                    }
                                }

                                div { class: "rounded-lg border border-border p-4 space-y-3",
                                    p { class: "text-sm font-medium text-foreground", "Top Up via Cashu Token" }
                                    textarea {
                                        class: "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary resize-y",
                                        rows: "2",
                                        placeholder: "cashuA...",
                                        value: "{cashu_token_input}",
                                        oninput: move |e| {
                                            cashu_token_input.set(e.value());
                                            cashu_error.set(None);
                                            cashu_success.set(None);
                                        },
                                    }
                                    if let Some(err) = cashu_error.read().as_ref() {
                                        p { class: "text-xs text-destructive break-all", "{err}" }
                                    }
                                    if let Some(msg) = cashu_success.read().as_ref() {
                                        p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{msg}" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60 cursor-pointer",
                                        disabled: *cashu_loading.read() || cashu_token_input.read().trim().is_empty(),
                                        onclick: move |_| {
                                            let token = cashu_token_input.peek().trim().to_string();
                                            if token.is_empty() {
                                                return;
                                            }
                                            let api_key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                            let base = state.peek().routstr_base_url.clone();
                                            let session_gen = crate::stores::auth_store::session_generation();
                                            cashu_loading.set(true);
                                            spawn(async move {
                                                let outcome = routstr::topup_with_cashu_with_base(base.as_deref(), &api_key, &token).await;
                                                if !crate::stores::auth_store::session_current(session_gen) {
                                                    return;
                                                }
                                                match outcome {
                                                    Ok(result) => {
                                                        let sats = result.msats.map(|m| m / 1000).unwrap_or(0);
                                                        cashu_success.set(Some(format!("Added {sats} sats")));
                                                        cashu_error.set(None);
                                                        cashu_token_input.set(String::new());
                                                        let stamp = request_generation.bump();
                                                        load_routstr_balance(
                                                            balance,
                                                            balance_loading,
                                                            balance_error,
                                                            base,
                                                            api_key,
                                                            Some((request_generation, stamp)),
                                                        );
                                                    }
                                                    Err(err) => cashu_error.set(Some(err)),
                                                }
                                                cashu_loading.set(false);
                                            });
                                        },
                                        if *cashu_loading.read() { "Processing..." } else { "Top Up" }
                                    }
                                }

                                div { class: "rounded-lg border border-border p-4 space-y-3",
                                    p { class: "text-sm font-medium text-foreground", "Withdraw" }
                                    p { class: "text-xs text-muted-foreground",
                                        "Withdraw your remaining balance as a Cashu token (claimable in 1 click into your built-in wallet or any external Cashu wallet)."
                                    }
                                    button {
                                        r#type: "button",
                                        class: "rounded-lg border border-destructive/30 px-4 py-2 text-sm text-destructive transition hover:bg-destructive/10 disabled:opacity-60 cursor-pointer",
                                        disabled: *refund_loading.read(),
                                        onclick: move |_| {
                                            let api_key = state.peek().routstr_api_key.clone().unwrap_or_default();
                                            let base = state.peek().routstr_base_url.clone();
                                            let account_key = peek_account_key();
                                            let session_gen = crate::stores::auth_store::session_generation();
                                            let toast_api = toast;
                                            refund_loading.set(true);
                                            refund_error.set(None);
                                            spawn_forever_catch_unwind("routstr_cashu_withdraw", async move {
                                                let outcome = routstr::refund_with_base(base.as_deref(), &api_key).await;
                                                match outcome {
                                                    Ok(result) => {
                                                        // Persist refund bearer token unconditionally BEFORE checking UI
                                                        // mount state so navigating away mid-withdraw can never lose funds.
                                                        let has_token = result
                                                            .token
                                                            .as_ref()
                                                            .is_some_and(|t| !t.trim().is_empty());
                                                        if has_token {
                                                            save_pending_routstr_refund(&account_key, &result).await;
                                                        }
                                                        if !crate::stores::auth_store::session_current(session_gen) {
                                                            return;
                                                        }
                                                        if let Ok(mut w) = refund_copied.try_write() {
                                                            *w = false;
                                                        }
                                                        let mounted = refund_result
                                                            .try_write()
                                                            .map(|mut w| *w = Some(result))
                                                            .is_ok();
                                                        if let Ok(mut w) = refund_error.try_write() {
                                                            *w = None;
                                                        }
                                                        if mounted {
                                                            load_routstr_balance(
                                                                balance,
                                                                balance_loading,
                                                                balance_error,
                                                                base,
                                                                api_key,
                                                                None,
                                                            );
                                                        } else if has_token {
                                                            toast_api.info(
                                                                "Routstr refund token saved — open AI Settings → Routstr to claim it."
                                                                    .to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(6)),
                                                            );
                                                        }
                                                    }
                                                    Err(err) => {
                                                        if crate::stores::auth_store::session_current(session_gen) {
                                                            let mounted = refund_error
                                                                .try_write()
                                                                .map(|mut w| *w = Some(err.clone()))
                                                                .is_ok();
                                                            if !mounted {
                                                                toast_api.error(
                                                                    format!("Routstr withdraw failed: {err}"),
                                                                    ToastOptions::new().duration(Duration::from_secs(5)),
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                                if crate::stores::auth_store::session_current(session_gen)
                                                    && let Ok(mut w) = refund_loading.try_write()
                                                {
                                                    *w = false;
                                                }
                                            });
                                        },
                                        if *refund_loading.read() { "Processing..." } else { "Withdraw Remaining Balance" }
                                    }
                                    if let Some(err) = refund_error.read().as_ref() {
                                        p { class: "text-xs text-destructive", "{err}" }
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "direct_digital_payments"))]
                        {
                            rsx! {}
                        }
                    }

                    // Replace key
                    div { class: "pt-2 space-y-1.5",
                        {
                            #[cfg(feature = "direct_digital_payments")]
                            const REPLACE_KEY_NOTE: &str = "Note: Routstr API keys have no server-side revocation. If this key may be compromised, drain its remaining balance via Withdraw / Refund above before replacing it.";
                            #[cfg(not(feature = "direct_digital_payments"))]
                            const REPLACE_KEY_NOTE: &str = "Note: Routstr API keys have no server-side revocation. If this key may be compromised, drain its remaining balance via Refund on your Routstr node before replacing it.";
                            rsx! {
                                p { class: "text-xs text-muted-foreground", "{REPLACE_KEY_NOTE}" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let mut next_state = state.peek().clone();
                                next_state.routstr_api_key = None;
                                save.call((next_state, None));
                                request_generation.bump();
                                history_guard.bump();
                                balance.set(None);
                                balance_error.set(None);
                                history_entries.set(Vec::new());
                                history_error.set(None);
                                show_history.set(false);
                                last_loaded_pair.set((None, None));
                                #[cfg(feature = "direct_digital_payments")]
                                {
                                    topup_invoice.set(None);
                                    topup_poll_paused.set(false);
                                    topup_error.set(None);
                                    cashu_success.set(None);
                                    cashu_error.set(None);
                                    let account_key = peek_account_key();
                                    spawn(async move {
                                        clear_pending_routstr_invoice("topup", &account_key).await;
                                    });
                                }
                            },
                            "Replace Key"
                        }
                    }
                }
            }
        }
    }
}

fn load_routstr_balance(
    mut balance: Signal<Option<RoutstrBalance>>,
    mut balance_loading: Signal<bool>,
    mut balance_error: Signal<Option<String>>,
    base_url: Option<String>,
    api_key: String,
    request_generation: Option<(StaleGuard, u64)>,
) {
    let session_gen = crate::stores::auth_store::session_generation();
    if let Ok(mut w) = balance_loading.try_write() {
        *w = true;
    }
    if let Ok(mut w) = balance_error.try_write() {
        *w = None;
    }
    spawn(async move {
        let current = || {
            crate::stores::auth_store::session_current(session_gen)
                && request_generation
                    .as_ref()
                    .is_none_or(|(signal, generation)| !signal.is_stale(*generation))
        };
        match routstr::get_balance_with_base(base_url.as_deref(), &api_key).await {
            Ok(result) => {
                if current()
                    && let Ok(mut w) = balance.try_write()
                {
                    *w = Some(result);
                }
            }
            Err(err) => {
                if current()
                    && let Ok(mut w) = balance_error.try_write()
                {
                    *w = Some(err);
                }
            }
        }
        if current()
            && let Ok(mut w) = balance_loading.try_write()
        {
            *w = false;
        }
    });
}
