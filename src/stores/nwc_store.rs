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
/// Save NWC URI to platform secure storage (OS keyring on desktop, Android
/// Keystore AES-256-GCM on mobile, browser storage on web) and remove any
/// legacy plaintext file/storage copies.
pub(crate) fn save_nwc_uri_secure(uri: &str) -> std::result::Result<(), String> {
    crate::platform::secure_storage::set_secret(STORAGE_KEY_NWC_URI, uri)?;
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
    Ok(())
}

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

fn delete_nwc_uri_secure() {
    let _ = crate::platform::secure_storage::delete_secret(STORAGE_KEY_NWC_URI);
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
}

async fn save_nwc_uri_secure_async(uri: &str) -> std::result::Result<(), String> {
    #[cfg(feature = "native")]
    {
        let uri = uri.to_string();
        tokio::task::spawn_blocking(move || save_nwc_uri_secure(&uri))
            .await
            .map_err(|e| format!("Failed to save NWC URI: {e}"))?
    }
    #[cfg(not(feature = "native"))]
    {
        save_nwc_uri_secure(uri)
    }
}

async fn load_nwc_uri_secure_async() -> Option<String> {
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
    #[cfg(feature = "native")]
    {
        let _ = tokio::task::spawn_blocking(delete_nwc_uri_secure).await;
    }
    #[cfg(not(feature = "native"))]
    {
        delete_nwc_uri_secure();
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

/// Connect to NWC using a connection URI
/// If remember_wallet is true, the URI will be stored securely
pub async fn connect_nwc(
    uri_string: &str,
    remember_wallet: bool,
) -> std::result::Result<(), String> {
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
    match nwc.get_info().await {
        Ok(info) => {
            log::info!(
                "Connected to NWC wallet: {}",
                info.alias.as_deref().unwrap_or("Unknown")
            );
            if remember_wallet {
                save_nwc_uri_secure_async(uri_string.trim()).await?;
            } else {
                delete_nwc_uri_secure_async().await;
                delete_nwc_uri();
            }
            let prev = NWC_CLIENT.write().replace(Arc::new(nwc));
            if let Some(old) = prev {
                crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
                    old.shutdown().await;
                });
            }
            *NWC_STATUS.write() = ConnectionStatus::Connected;
            crate::platform::spawn::spawn_forever_catch_unwind("nwc_refresh_balance", async {
                let _ = refresh_balance().await;
            });
            Ok(())
        }
        Err(e) => {
            nwc.shutdown().await;
            let error_msg = format!("Failed to connect to wallet: {}", e);
            *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
            Err(error_msg)
        }
    }
}
/// Reconnect the active NWC wallet transport after a native SOCKS5/Tor proxy
/// change so subsequent wallet RPCs use the updated proxy.
pub async fn reapply_proxy() -> std::result::Result<(), String> {
    if NWC_CLIENT.peek().is_none() {
        return Ok(());
    }
    let Some(uri) = load_nwc_uri_secure_async().await.or_else(load_nwc_uri) else {
        return Ok(());
    };
    connect_nwc(&uri, true).await
}

/// Disconnect from NWC
/// If preserve_storage is true, the stored URI is kept for reconnection
pub fn disconnect_nwc(preserve_storage: bool) {
    let prev = NWC_CLIENT.write().take();
    if let Some(old) = prev {
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
            old.shutdown().await;
        });
    }
    *NWC_STATUS.write() = ConnectionStatus::Disconnected;
    *NWC_BALANCE.write() = None;
    if !preserve_storage {
        delete_nwc_uri();
        #[cfg(feature = "native")]
        {
            crate::platform::spawn::spawn_forever_catch_unwind("nwc_delete_secret", async move {
                delete_nwc_uri_secure_async().await;
            });
        }
        #[cfg(not(feature = "native"))]
        {
            delete_nwc_uri_secure();
        }
    }
    log::info!("Disconnected from NWC wallet");
}
/// Restore NWC connection from persistent storage
pub async fn restore_connection() {
    let secure_uri = load_nwc_uri_secure_async().await;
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
                disconnect_nwc(true);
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
    let client = NWC_CLIENT.read().clone().ok_or("NWC not connected")?;
    let response = client
        .get_balance()
        .await
        .map_err(|e| format!("Failed to get balance: {}", e))?;
    Ok(response.balance)
}
/// Refresh the cached balance
pub async fn refresh_balance() -> std::result::Result<(), String> {
    match get_balance().await {
        Ok(balance) => {
            *NWC_BALANCE.write() = Some(balance);
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to refresh balance: {}", e);
            Err(e)
        }
    }
}
/// Pay a lightning invoice
pub async fn pay_invoice(invoice: String) -> std::result::Result<PayInvoiceResponse, String> {
    let client = NWC_CLIENT.read().clone().ok_or("NWC not connected")?;
    let request = PayInvoiceRequest::new(&invoice);
    match client.pay_invoice(request).await {
        Ok(response) => {
            spawn(async {
                let _ = refresh_balance().await;
            });
            Ok(response)
        }
        Err(e) => {
            let error_msg = format_nwc_error(e);
            Err(error_msg)
        }
    }
}
/// Pay a keysend payment to a Lightning node
pub async fn pay_keysend(
    pubkey: String,
    amount_msats: u64,
    tlv_records: Vec<KeysendTLVRecord>,
) -> std::result::Result<PayKeysendResponse, String> {
    let client = NWC_CLIENT.read().clone().ok_or("NWC not connected")?;
    let request = PayKeysendRequest {
        id: None,
        amount: amount_msats,
        pubkey,
        preimage: None,
        tlv_records,
    };
    match client.pay_keysend(request).await {
        Ok(response) => {
            spawn(async {
                let _ = refresh_balance().await;
            });
            Ok(response)
        }
        Err(e) => Err(format_nwc_error(e)),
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
            spawn(async {
                let _ = refresh_balance().await;
            });
            Ok(response)
        }
        Err(e) => Err(format_nwc_error(e)),
    }
}
