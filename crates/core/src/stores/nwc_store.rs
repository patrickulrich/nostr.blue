use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nwc::prelude::*;
use std::str::FromStr;
use std::sync::Arc;

const STORAGE_KEY_NWC_URI: &str = "nwc_uri";
/// Connection status for NWC
#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}
/// Global NWC client
pub static NWC_CLIENT: GlobalSignal<Option<Arc<NostrWalletConnect>>> = Signal::global(|| None);
/// Connection status
pub static NWC_STATUS: GlobalSignal<ConnectionStatus> =
    Signal::global(|| ConnectionStatus::Disconnected);
/// Cached wallet balance in millisatoshis
pub static NWC_BALANCE: GlobalSignal<Option<u64>> = Signal::global(|| None);
/// Metadata reported by the connected NWC service (`get_info`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NwcWalletInfo {
    pub alias: Option<String>,
    pub methods: Vec<String>,
    pub network: Option<String>,
    pub pubkey: Option<String>,
}
/// Cached wallet metadata from NIP-47 `get_info`.
pub static NWC_INFO: GlobalSignal<Option<NwcWalletInfo>> = Signal::global(|| None);
static NWC_STORAGE_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
static NWC_STORAGE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Tracks whether the currently active NWC session was established with
/// `remember_wallet = true` so `reapply_proxy()` preserves ephemeral sessions
/// without accidentally persisting their URI to storage.
static NWC_REMEMBER_WALLET: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn load_nwc_uri_secure() -> Option<String> {
    if let Some(val) = crate::platform::secure_storage::get_or_migrate(STORAGE_KEY_NWC_URI) {
        return Some(val);
    }
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        if let Ok(legacy) = std::fs::read_to_string(&legacy_path) {
            let trimmed = legacy.trim().to_string();
            if !trimmed.is_empty() {
                if crate::platform::secure_storage::set_secret(STORAGE_KEY_NWC_URI, &trimmed)
                    .is_ok()
                {
                    let _ = std::fs::remove_file(&legacy_path);
                }
                return Some(trimmed);
            }
        }
    }
    None
}

pub(crate) async fn save_nwc_uri_secure_async(uri: &str) -> std::result::Result<(), String> {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    NWC_STORAGE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::platform::secure_storage::set_secret_async(STORAGE_KEY_NWC_URI, uri).await?;
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
    Ok(())
}

async fn load_nwc_uri_secure_async() -> Option<String> {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    #[cfg(feature = "native")]
    {
        tokio::task::spawn_blocking(load_nwc_uri_secure)
            .await
            .ok()
            .flatten()
    }
    #[cfg(not(feature = "native"))]
    {
        load_nwc_uri_secure()
    }
}

async fn delete_nwc_uri_secure_async() {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    delete_nwc_uri();
    let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_NWC_URI).await;
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
}

async fn delete_nwc_uri_secure_if_gen(expected_gen: u64) {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    if NWC_STORAGE_GEN.load(std::sync::atomic::Ordering::SeqCst) != expected_gen {
        log::debug!("Skipping stale NWC secret delete superseded by a newer save");
        return;
    }
    delete_nwc_uri();
    let _ = crate::platform::secure_storage::delete_secret_async(STORAGE_KEY_NWC_URI).await;
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
}
/// Load NWC URI from persistent storage (legacy - for backward compatibility)
fn load_nwc_uri() -> Option<String> {
    crate::platform::storage::get_string(STORAGE_KEY_NWC_URI)
}
/// Delete NWC URI from persistent storage
fn delete_nwc_uri() {
    let _ = crate::platform::storage::delete(STORAGE_KEY_NWC_URI);
}

/// Return the current reusable NWC URI from storage.
///
/// This is intended for features that need to reuse the user's configured
/// wallet connection, such as PPQ auto-topup setup.
#[cfg_attr(not(feature = "ai_chat"), allow(dead_code))]
pub fn current_nwc_uri() -> Option<String> {
    load_nwc_uri_secure().or_else(load_nwc_uri)
}

/// Validate that an NWC wallet reports Bitcoin mainnet (or omits the optional
/// NIP-47 `network` field). Rejects testnet, signet, regtest, and unknown
/// non-mainnet networks so funds/invoices cannot be mixed across networks.
fn validate_nwc_mainnet(network: Option<&str>) -> std::result::Result<(), String> {
    let Some(raw) = network.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "mainnet" | "bitcoin" | "main" | "btc") {
        Ok(())
    } else {
        Err(format!(
            "Unsupported NWC wallet network '{raw}': only Bitcoin mainnet wallets are supported"
        ))
    }
}

/// Connect to NWC using a connection URI
/// If remember_wallet is true, the URI will be stored securely
pub async fn connect_nwc(
    uri_string: &str,
    remember_wallet: bool,
) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    NWC_STATUS.write().clone_from(&ConnectionStatus::Connecting);
    let uri = NostrWalletConnectUri::from_str(uri_string.trim()).map_err(|e| {
        let error_msg = format!("Invalid NWC URI: {}", e);
        *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
        error_msg
    })?;
    // Use a 60-second NWC request timeout so multi-hop Lightning routes and
    // Mostro hold invoices don't spuriously time out at the 10-second default.
    // Route NWC relay traffic through the active native SOCKS5/Tor proxy when set.
    let nwc = NostrWalletConnect::builder(uri)
        .timeout(std::time::Duration::from_secs(60))
        .relay(crate::stores::nostr_client::active_relay_options_with_proxy())
        .build();
    // Wrap `get_info()` in a bounded 20-second timeout because `nwc 0.45.3`'s
    // internal `get_wallet_cipher()` relay fetch has no upper timeout.
    let info_result = {
        use futures::future::{select, Either};
        let req = std::pin::pin!(async { nwc.get_info().await });
        let timer = std::pin::pin!(crate::platform::timer::sleep_ms(20_000));
        match select(req, timer).await {
            Either::Left((res, _)) => res.map_err(|e| format!("Failed to connect to wallet: {}", e)),
            Either::Right((_, _)) => {
                Err("Timed out connecting to NWC wallet (20s)".to_string())
            }
        }
    };
    match info_result {
        Ok(info) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                nwc.shutdown().await;
                return Err("Session changed while connecting NWC wallet".to_string());
            }
            if let Err(net_err) = validate_nwc_mainnet(info.network.as_deref()) {
                nwc.shutdown().await;
                if crate::stores::auth_store::session_current(session_gen) {
                    *NWC_STATUS.write() = ConnectionStatus::Error(net_err.clone());
                }
                return Err(net_err);
            }
            log::info!(
                "Connected to NWC wallet: {}",
                info.alias.as_deref().unwrap_or("Unknown")
            );
            if remember_wallet {
                if let Err(e) = save_nwc_uri_secure_async(uri_string.trim()).await {
                    nwc.shutdown().await;
                    if crate::stores::auth_store::session_current(session_gen) {
                        *NWC_STATUS.write() = ConnectionStatus::Error(e.clone());
                    }
                    return Err(e);
                }
            } else {
                delete_nwc_uri_secure_async().await;
            }
            if !crate::stores::auth_store::session_current(session_gen) {
                nwc.shutdown().await;
                return Err("Session changed while saving NWC wallet".to_string());
            }
            let wallet_info = NwcWalletInfo {
                alias: info.alias.clone(),
                methods: info.methods.iter().map(ToString::to_string).collect(),
                network: info.network.clone(),
                pubkey: info.pubkey.clone(),
            };
            NWC_REMEMBER_WALLET.store(remember_wallet, std::sync::atomic::Ordering::SeqCst);
            let prev = NWC_CLIENT.write().replace(Arc::new(nwc));
            if let Some(old) = prev {
                crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
                    old.shutdown().await;
                });
            }
            *NWC_INFO.write() = Some(wallet_info);
            *NWC_STATUS.write() = ConnectionStatus::Connected;
            crate::platform::spawn::spawn_forever_catch_unwind("nwc_refresh_balance", async {
                let _ = refresh_balance().await;
            });
            Ok(())
        }
        Err(error_msg) => {
            nwc.shutdown().await;
            if crate::stores::auth_store::session_current(session_gen) {
                *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
            }
            Err(error_msg)
        }
    }
}
/// Reconnect the active NWC wallet transport after a native SOCKS5/Tor proxy
/// change so subsequent wallet RPCs use the updated proxy.
///
/// Extracts the URI directly from the live `NWC_CLIENT` when connected so
/// ephemeral (`remember_wallet = false`) sessions are also reconnected through
/// the proxy without persisting their URI to storage, and shuts down/clears the
/// pre-proxy client BEFORE reconnecting so proxy failures fail closed.
pub async fn reapply_proxy() -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let active_client = NWC_CLIENT.write().take();
    let (uri, remember_wallet) = if let Some(old_client) = active_client {
        let active_uri = old_client.uri().to_string();
        let remember = NWC_REMEMBER_WALLET.load(std::sync::atomic::Ordering::SeqCst);
        // Fail-closed: clear live status/metadata and shut down the old
        // pre-proxy client BEFORE reconnecting so clearnet traffic can never
        // stay live if the proxy reconnect fails.
        *NWC_BALANCE.write() = None;
        *NWC_INFO.write() = None;
        *NWC_STATUS.write() = ConnectionStatus::Connecting;
        old_client.shutdown().await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
        (active_uri, remember)
    } else {
        if !crate::stores::auth_store::is_authenticated() {
            return Ok(());
        }
        let Some(stored_uri) = load_nwc_uri_secure_async().await.or_else(load_nwc_uri) else {
            return Ok(());
        };
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
        (stored_uri, true)
    };

    match connect_nwc(&uri, remember_wallet).await {
        Ok(()) => Ok(()),
        Err(e) => {
            let msg = format!(
                "NWC wallet disconnected after proxy change (reconnect failed: {e})"
            );
            if crate::stores::auth_store::session_current(session_gen) {
                *NWC_CLIENT.write() = None;
                *NWC_BALANCE.write() = None;
                *NWC_INFO.write() = None;
                *NWC_STATUS.write() = ConnectionStatus::Error(msg.clone());
            }
            Err(msg)
        }
    }
}

/// Disconnect from NWC asynchronously, awaiting secure-storage deletion so
/// account switches cannot race a subsequent `save_nwc_uri_secure_async`.
pub async fn disconnect_nwc_async(preserve_storage: bool) {
    let prev = NWC_CLIENT.write().take();
    if let Some(old) = prev {
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
            old.shutdown().await;
        });
    }
    *NWC_STATUS.write() = ConnectionStatus::Disconnected;
    *NWC_BALANCE.write() = None;
    *NWC_INFO.write() = None;
    if !preserve_storage {
        NWC_REMEMBER_WALLET.store(false, std::sync::atomic::Ordering::SeqCst);
        crate::stores::wallet_balance_cache::clear_nwc_sats();
        NWC_STORAGE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        delete_nwc_uri_secure_async().await;
    }
    log::info!("Disconnected from NWC wallet");
}

/// Disconnect from NWC (synchronous UI entrypoint).
/// If preserve_storage is true, the stored URI is kept for reconnection.
pub fn disconnect_nwc(preserve_storage: bool) {
    let prev = NWC_CLIENT.write().take();
    if let Some(old) = prev {
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
            old.shutdown().await;
        });
    }
    *NWC_STATUS.write() = ConnectionStatus::Disconnected;
    *NWC_BALANCE.write() = None;
    *NWC_INFO.write() = None;
    if !preserve_storage {
        NWC_REMEMBER_WALLET.store(false, std::sync::atomic::Ordering::SeqCst);
        crate::stores::wallet_balance_cache::clear_nwc_sats();
        let gen_stamp = NWC_STORAGE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        delete_nwc_uri();
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_delete_secret", async move {
            delete_nwc_uri_secure_if_gen(gen_stamp).await;
        });
    }
    log::info!("Disconnected from NWC wallet");
}

/// Pure-memory reset for `NWC_INFO` during logout (`account_reset.rs`).
/// Performs zero storage or network I/O.
pub fn reset_nwc_info_memory() {
    NWC_REMEMBER_WALLET.store(false, std::sync::atomic::Ordering::SeqCst);
    if dioxus::core::Runtime::try_current().is_some() {
        *NWC_INFO.write() = None;
    }
}
/// Restore NWC connection from persistent storage
pub async fn restore_connection() {
    let session_gen = crate::stores::auth_store::session_generation();
    if !crate::stores::auth_store::is_authenticated() {
        log::debug!("Skipping NWC restore: no authenticated session");
        return;
    }
    let secure_uri = load_nwc_uri_secure_async().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let legacy_uri = if secure_uri.is_none() {
        load_nwc_uri()
    } else {
        None
    };
    match secure_uri.or_else(|| legacy_uri.clone()) {
        Some(uri) => {
            if legacy_uri.is_some() {
                log::info!(
                    "Restoring NWC connection from legacy storage (migrating to secure storage)"
                );
            } else {
                log::info!("Restoring NWC connection from secure storage");
            }
            if let Err(e) = connect_nwc(&uri, true).await {
                log::warn!("Failed to restore NWC connection: {}", e);
                if crate::stores::auth_store::session_current(session_gen) {
                    disconnect_nwc(true);
                }
            } else if legacy_uri.is_some() {
                delete_nwc_uri();
            }
        }
        None => {
            log::debug!("No NWC connection to restore");
        }
    }
}
/// Get wallet balance in millisatoshis
pub async fn get_balance() -> std::result::Result<u64, String> {
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let response = client
        .get_balance()
        .await
        .map_err(|e| format!("Failed to get balance: {}", e))?;
    Ok(response.balance)
}
/// Refresh the cached balance (guarded by session generation and active client
/// identity so stale in-flight responses from a prior account or connection
/// never overwrite the new session's balance).
pub async fn refresh_balance() -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let response = match client.get_balance().await {
        Ok(resp) => resp,
        Err(e) => {
            let msg = format!("Failed to get balance: {}", e);
            log::error!("{}", msg);
            return Err(msg);
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        log::debug!("Discarding stale NWC balance refresh after session change");
        return Ok(());
    }
    let still_active_client = NWC_CLIENT
        .peek()
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &client));
    if !still_active_client {
        log::debug!("Discarding stale NWC balance refresh after NWC client replacement");
        return Ok(());
    }
    let balance = response.balance;
    *NWC_BALANCE.write() = Some(balance);
    crate::stores::wallet_balance_cache::update_nwc_sats(balance / 1000);
    Ok(())
}
/// Outcome of an NWC invoice payment with NIP-47 `lookup_invoice` verification
/// on errors to prevent double-paying after transport timeouts/dropped responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NwcPayOutcome {
    /// Wallet confirmed payment settled or accepted (including hold invoices).
    Paid {
        preimage: Option<String>,
        fees_paid: Option<u64>,
    },
    /// Definitive non-payment (safe to fall back to WebLN/QR or retry).
    Failed(String),
    /// Payment may be in-flight or settled (pending, timeout/no-response, or
    /// unverifiable lookup). Callers MUST NOT silently fall back to another wallet!
    Ambiguous(String),
}

fn spawn_balance_refresh() {
    crate::platform::spawn::spawn_forever_catch_unwind("nwc_refresh_balance", async {
        let _ = refresh_balance().await;
    });
}

fn non_empty_preimage(preimage: &Option<String>) -> Option<String> {
    preimage
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
}

/// Classify a NIP-47 `LookupInvoiceResponse` into a payment outcome, or `None`
/// when the wallet returned no definitive settlement or failure indicator.
///
/// Checks `status.state` **first** so failed/pending responses that echo a
/// sender-generated keysend preimage are never misclassified as `Paid`.
fn classify_lookup_status(
    status: &LookupInvoiceResponse,
    is_keysend: bool,
) -> Option<NwcPayOutcome> {
    use nostr::nips::nip47::TransactionState;
    let preimage = non_empty_preimage(&status.preimage);
    match status.state {
        Some(TransactionState::Settled | TransactionState::Accepted) => {
            Some(NwcPayOutcome::Paid {
                preimage,
                fees_paid: Some(status.fees_paid),
            })
        }
        Some(TransactionState::Pending) => Some(NwcPayOutcome::Ambiguous(
            "NWC payment is still pending at your wallet; check your wallet before retrying to prevent double payment.".to_string(),
        )),
        Some(TransactionState::Failed | TransactionState::Expired) => Some(NwcPayOutcome::Failed(
            "Wallet reported invoice payment failed or expired".to_string(),
        )),
        None => {
            if status.settled_at.is_some_and(|t| t.as_secs() > 0) {
                return Some(NwcPayOutcome::Paid {
                    preimage,
                    fees_paid: Some(status.fees_paid),
                });
            }
            if preimage.is_some() {
                if !is_keysend {
                    return Some(NwcPayOutcome::Paid {
                        preimage,
                        fees_paid: Some(status.fees_paid),
                    });
                }
                // For keysend, the sender supplied the preimage upfront; without
                // an explicit Settled state or non-zero `settled_at`, treat as Ambiguous.
                return Some(NwcPayOutcome::Ambiguous(
                    "Keysend lookup echoed preimage without a settled state or timestamp; check your wallet before retrying.".to_string(),
                ));
            }
            None
        }
    }
}

fn is_ambiguous_nwc_error_kind(kind: nwc::error::ErrorKind) -> bool {
    matches!(
        kind,
        nwc::error::ErrorKind::NoResponse
            | nwc::error::ErrorKind::Sdk
            | nwc::error::ErrorKind::UnrelatedResponse
    )
}

/// Whether an NWC error may have left payment in-flight or settled at the wallet
/// (covers transport/unrelated-response errors AND NIP-47 `INTERNAL`/`OTHER` codes).
fn is_ambiguous_nwc_error(kind: nwc::error::ErrorKind, err_msg: &str) -> bool {
    if is_ambiguous_nwc_error_kind(kind) {
        return true;
    }
    kind == nwc::error::ErrorKind::Protocol
        && (err_msg.contains("[Internal]") || err_msg.contains("[Other]"))
}

/// Pay a lightning invoice via NWC and verify any error against `lookup_invoice`
/// before deciding whether fallback/retry is safe.
pub async fn pay_invoice_verified(invoice: String) -> NwcPayOutcome {
    let Some(client) = NWC_CLIENT.read().clone() else {
        return NwcPayOutcome::Failed("NWC not connected".to_string());
    };
    let request = PayInvoiceRequest::new(&invoice);
    match client.pay_invoice(request).await {
        Ok(response) => {
            spawn_balance_refresh();
            NwcPayOutcome::Paid {
                preimage: non_empty_preimage(&Some(response.preimage)),
                fees_paid: response.fees_paid,
            }
        }
        Err(err) => {
            let err_kind = err.kind();
            let err_msg = format_nwc_error(err);
            let ambiguous_transport = is_ambiguous_nwc_error(err_kind, &err_msg);
            log::warn!(
                "NWC pay_invoice returned error (ambiguous_transport={ambiguous_transport}): {err_msg}; checking lookup_invoice"
            );
            match lookup_invoice(Some(invoice), None).await {
                Ok(status) => match classify_lookup_status(&status, false) {
                    Some(outcome @ NwcPayOutcome::Paid { .. }) => {
                        log::info!("NWC lookup_invoice confirmed payment settled/accepted");
                        spawn_balance_refresh();
                        outcome
                    }
                    Some(NwcPayOutcome::Ambiguous(msg)) => NwcPayOutcome::Ambiguous(msg),
                    Some(NwcPayOutcome::Failed(_)) => NwcPayOutcome::Failed(err_msg),
                    None => {
                        if ambiguous_transport {
                            NwcPayOutcome::Ambiguous(format!(
                                "NWC payment did not receive a response and status could not be confirmed ({err_msg}). Check your wallet before retrying to avoid double payment."
                            ))
                        } else {
                            NwcPayOutcome::Failed(err_msg)
                        }
                    }
                },
                Err(lookup_err) => {
                    log::debug!("NWC lookup_invoice after pay error also failed: {lookup_err}");
                    if ambiguous_transport {
                        NwcPayOutcome::Ambiguous(format!(
                            "NWC payment did not receive a response and status could not be confirmed ({err_msg}). Check your wallet before retrying to avoid double payment."
                        ))
                    } else {
                        NwcPayOutcome::Failed(err_msg)
                    }
                }
            }
        }
    }
}

/// Pay a keysend payment via NWC using a pre-generated 32-byte preimage and
/// SHA-256 payment hash so ambiguous timeouts/errors can be verified via
/// `lookup_invoice(None, Some(payment_hash))` before declaring failure.
pub async fn pay_keysend_verified(
    pubkey: String,
    amount_msats: u64,
    tlv_records: Vec<KeysendTLVRecord>,
) -> NwcPayOutcome {
    use rand::RngCore;
    use sha2::{Digest, Sha256};

    let Some(client) = NWC_CLIENT.read().clone() else {
        return NwcPayOutcome::Failed("NWC not connected".to_string());
    };

    let mut preimage_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut preimage_bytes);
    let preimage_hex = hex::encode(preimage_bytes);
    let payment_hash_hex = hex::encode(Sha256::digest(preimage_bytes));

    let request = PayKeysendRequest {
        id: None,
        amount: amount_msats,
        pubkey,
        preimage: Some(preimage_hex),
        tlv_records,
    };

    match client.pay_keysend(request).await {
        Ok(response) => {
            spawn_balance_refresh();
            NwcPayOutcome::Paid {
                preimage: non_empty_preimage(&Some(response.preimage)),
                fees_paid: response.fees_paid,
            }
        }
        Err(err) => {
            let err_kind = err.kind();
            let err_msg = format_nwc_error(err);
            let ambiguous_transport = is_ambiguous_nwc_error(err_kind, &err_msg);
            log::warn!(
                "NWC pay_keysend returned error (ambiguous_transport={ambiguous_transport}): {err_msg}; checking lookup_invoice by payment_hash"
            );
            match lookup_invoice(None, Some(payment_hash_hex)).await {
                Ok(status) => match classify_lookup_status(&status, true) {
                    Some(outcome @ NwcPayOutcome::Paid { .. }) => {
                        log::info!("NWC lookup_invoice confirmed keysend payment settled");
                        spawn_balance_refresh();
                        outcome
                    }
                    Some(NwcPayOutcome::Ambiguous(msg)) => NwcPayOutcome::Ambiguous(msg),
                    Some(NwcPayOutcome::Failed(_)) => NwcPayOutcome::Failed(err_msg),
                    None => {
                        if ambiguous_transport {
                            NwcPayOutcome::Ambiguous(format!(
                                "Keysend response timed out and settlement could not be confirmed ({err_msg}). Check your wallet before retrying."
                            ))
                        } else {
                            NwcPayOutcome::Failed(err_msg)
                        }
                    }
                },
                Err(lookup_err) => {
                    log::debug!("NWC lookup_invoice after keysend error also failed: {lookup_err}");
                    if ambiguous_transport {
                        NwcPayOutcome::Ambiguous(format!(
                            "Keysend response timed out and settlement could not be confirmed ({err_msg}). Check your wallet before retrying."
                        ))
                    } else {
                        NwcPayOutcome::Failed(err_msg)
                    }
                }
            }
        }
    }
}

/// Format NWC errors into user-friendly messages
fn format_nwc_error(error: nwc::error::Error) -> String {
    format!("{}", error)
}
/// Check if NWC is connected
pub fn is_connected() -> bool {
    NWC_CLIENT.read().is_some()
}
/// List recent NWC wallet transactions via NIP-47 `list_transactions`.
pub async fn list_transactions(
    limit: u64,
    offset: u64,
    unpaid: bool,
) -> std::result::Result<Vec<LookupInvoiceResponse>, String> {
    let client = NWC_CLIENT.read().clone().ok_or("NWC not connected")?;
    let params = ListTransactionsRequest {
        from: None,
        until: None,
        limit: Some(limit),
        offset: Some(offset),
        unpaid: Some(unpaid),
        transaction_type: None,
    };
    client
        .list_transactions(params)
        .await
        .map_err(format_nwc_error)
}

/// Look up a single Lightning invoice or payment hash via NIP-47 `lookup_invoice`.
pub async fn lookup_invoice(
    invoice: Option<String>,
    payment_hash: Option<String>,
) -> std::result::Result<LookupInvoiceResponse, String> {
    let client = NWC_CLIENT.read().clone().ok_or("NWC not connected")?;
    let request = LookupInvoiceRequest {
        payment_hash,
        invoice,
    };
    client
        .lookup_invoice(request)
        .await
        .map_err(format_nwc_error)
}

/// Generate a Lightning invoice via NWC
#[cfg_attr(not(any(feature = "mostro", feature = "marketplace")), allow(dead_code))]
pub async fn make_invoice(
    amount_msats: u64,
    description: Option<String>,
    expiry_secs: Option<u64>,
) -> std::result::Result<MakeInvoiceResponse, String> {
    let client = NWC_CLIENT.read().clone().ok_or("NWC not connected")?;
    let request = MakeInvoiceRequest {
        amount: amount_msats,
        description,
        description_hash: None,
        expiry: expiry_secs,
    };
    match client.make_invoice(request).await {
        Ok(response) => {
            spawn_balance_refresh();
            Ok(response)
        }
        Err(e) => Err(format_nwc_error(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip47::{TransactionState, TransactionType};
    use nostr::types::Timestamp;

    fn sample_lookup(
        state: Option<TransactionState>,
        preimage: Option<&str>,
        settled_at: Option<u64>,
    ) -> LookupInvoiceResponse {
        LookupInvoiceResponse {
            transaction_type: Some(TransactionType::Outgoing),
            state,
            invoice: None,
            description: None,
            description_hash: None,
            preimage: preimage.map(str::to_string),
            payment_hash: "00".repeat(32),
            amount: 1000,
            fees_paid: 10,
            created_at: Timestamp::from(1_700_000_000),
            expires_at: None,
            settled_at: settled_at.map(Timestamp::from),
            metadata: None,
        }
    }

    #[test]
    fn classify_lookup_status_handles_all_wallet_representations() {
        // Explicit Settled and Accepted (hold invoice) -> Paid.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Settled), Some("abc"), None), false),
            Some(NwcPayOutcome::Paid { preimage: Some(p), .. }) if p == "abc"
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Accepted), None, None), false),
            Some(NwcPayOutcome::Paid { preimage: None, .. })
        ));
        // Omitted state + non-zero settled_at or non-empty preimage (non-keysend) -> Paid.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, None, Some(1_700_000_100)), false),
            Some(NwcPayOutcome::Paid { .. })
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, Some("deadbeef"), None), false),
            Some(NwcPayOutcome::Paid { preimage: Some(p), .. }) if p == "deadbeef"
        ));
        // Keysend with omitted state and echoed preimage (no settled_at) MUST be Ambiguous, not Paid!
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, Some("deadbeef"), None), true),
            Some(NwcPayOutcome::Ambiguous(_))
        ));
        // Keysend with explicit Failed state and echoed preimage MUST be Failed, not Paid!
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Failed), Some("deadbeef"), None), true),
            Some(NwcPayOutcome::Failed(_))
        ));
        // Keysend with omitted state and positive settled_at -> Paid.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, Some("deadbeef"), Some(1_700_000_100)), true),
            Some(NwcPayOutcome::Paid { .. })
        ));
        // Empty string preimage with state: None must NOT count as Paid!
        assert_eq!(
            classify_lookup_status(&sample_lookup(None, Some(""), None), false),
            None
        );
        // Pending -> Ambiguous; Failed/Expired -> Failed.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Pending), None, None), false),
            Some(NwcPayOutcome::Ambiguous(_))
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Failed), None, None), false),
            Some(NwcPayOutcome::Failed(_))
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Expired), None, None), false),
            Some(NwcPayOutcome::Failed(_))
        ));
    }

    #[test]
    fn nwc_error_kind_classifies_no_response_sdk_unrelated_and_internal_as_ambiguous() {
        assert!(is_ambiguous_nwc_error_kind(nwc::error::ErrorKind::NoResponse));
        assert!(is_ambiguous_nwc_error_kind(nwc::error::ErrorKind::Sdk));
        assert!(is_ambiguous_nwc_error_kind(nwc::error::ErrorKind::UnrelatedResponse));
        assert!(!is_ambiguous_nwc_error_kind(nwc::error::ErrorKind::Protocol));
        assert!(is_ambiguous_nwc_error(
            nwc::error::ErrorKind::Protocol,
            "wallet timeout [Internal]"
        ));
        assert!(is_ambiguous_nwc_error(
            nwc::error::ErrorKind::Protocol,
            "unknown failure [Other]"
        ));
        assert!(!is_ambiguous_nwc_error(
            nwc::error::ErrorKind::Protocol,
            "insufficient balance [InsufficientBalance]"
        ));
    }

    #[test]
    fn validate_nwc_mainnet_allows_mainnet_and_rejects_test_networks() {
        assert!(validate_nwc_mainnet(None).is_ok());
        assert!(validate_nwc_mainnet(Some("")).is_ok());
        assert!(validate_nwc_mainnet(Some("  ")).is_ok());
        assert!(validate_nwc_mainnet(Some("mainnet")).is_ok());
        assert!(validate_nwc_mainnet(Some("Mainnet")).is_ok());
        assert!(validate_nwc_mainnet(Some("bitcoin")).is_ok());
        assert!(validate_nwc_mainnet(Some("main")).is_ok());
        assert!(validate_nwc_mainnet(Some("testnet")).is_err());
        assert!(validate_nwc_mainnet(Some("testnet4")).is_err());
        assert!(validate_nwc_mainnet(Some("signet")).is_err());
        assert!(validate_nwc_mainnet(Some("regtest")).is_err());
        assert!(validate_nwc_mainnet(Some("mutinynet")).is_err());
    }
}
