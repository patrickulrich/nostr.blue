use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nwc::prelude::*;
use std::str::FromStr;
use std::sync::Arc;

#[cfg(all(feature = "web", feature = "native"))]
compile_error!("Cannot enable both 'web' and 'native' features simultaneously");

#[cfg(not(any(feature = "web", feature = "native")))]
compile_error!("Must enable either 'web' or 'native' feature");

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
/// Save NWC URI to secure storage (file with restricted permissions on native, web storage on web)
///
/// On unix the file is created owner-only (`0o600`) from its first byte via
/// [`crate::platform::storage::write_private_file`]. The previous write-then-chmod
/// left the URI — which embeds the wallet's spending secret — world-readable
/// for the window between the two calls. A pre-existing file (possibly with
/// looser permissions from an older build) is recreated rather than
/// truncated. Any failure removes the file so no partially-written or
/// wrongly-permissioned secret is left behind.
#[cfg(feature = "native")]
pub(crate) fn save_nwc_uri_secure(uri: &str) -> std::result::Result<(), String> {
    use std::fs;
    let dir = crate::platform::storage::data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create storage directory: {}", e))?;
    let path = dir.join("nwc_uri.secure");
    if let Err(e) = crate::platform::storage::write_private_file(&path, uri.as_bytes()) {
        let _ = fs::remove_file(&path);
        return Err(format!("Failed to write secure file: {e}"));
    }
    #[cfg(windows)]
    {
        use std::process::Command;

        let username = std::env::var("USERNAME").map_err(|e| {
            format!(
                "Failed to determine current Windows user for {:?}: {}",
                path, e
            )
        })?;
        let grant_arg = format!("{username}:F");
        let status = Command::new("icacls")
            .arg(&path)
            .arg("/inheritance:r")
            .arg("/grant:r")
            .arg(&grant_arg)
            .status()
            .map_err(|e| {
                let _ = fs::remove_file(&path);
                format!("Failed to set permissions on {:?}: {}", path, e)
            })?;
        if !status.success() {
            let _ = fs::remove_file(&path);
            return Err(format!(
                "Failed to set permissions on {:?}: icacls exited with {}",
                path, status
            ));
        }
    }
    Ok(())
}
#[cfg(feature = "native")]
fn load_nwc_uri_secure() -> Option<String> {
    use std::fs;
    let dir = crate::platform::storage::data_dir();
    let path = dir.join("nwc_uri.secure");
    fs::read_to_string(&path).ok()
}
#[cfg(feature = "native")]
fn delete_nwc_uri_secure() {
    use std::fs;
    let dir = crate::platform::storage::data_dir();
    let path = dir.join("nwc_uri.secure");
    let _ = fs::remove_file(path);
}
/// Save NWC URI to storage (web - "secure" is naming convention, maps to same localStorage key)
#[cfg(feature = "web")]
pub(crate) fn save_nwc_uri_secure(uri: &str) -> std::result::Result<(), String> {
    crate::platform::storage::set_string(STORAGE_KEY_NWC_URI, uri)
}
/// Load NWC URI from storage (web - "secure" is naming convention, maps to same localStorage key)
#[cfg(feature = "web")]
fn load_nwc_uri_secure() -> Option<String> {
    crate::platform::storage::get_string(STORAGE_KEY_NWC_URI)
}
/// Delete NWC URI from storage (web - "secure" is naming convention, maps to same localStorage key)
#[cfg(feature = "web")]
fn delete_nwc_uri_secure() {
    let _ = crate::platform::storage::delete(STORAGE_KEY_NWC_URI);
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
    let nwc = NostrWalletConnect::new(uri);
    match nwc.get_info().await {
        Ok(info) => {
            log::info!(
                "Connected to NWC wallet: {}",
                info.alias.as_deref().unwrap_or("Unknown")
            );
            if remember_wallet {
                save_nwc_uri_secure(uri_string.trim())?;
            } else {
                delete_nwc_uri_secure();
                delete_nwc_uri();
            }
            *NWC_CLIENT.write() = Some(Arc::new(nwc));
            *NWC_STATUS.write() = ConnectionStatus::Connected;
            spawn(async {
                let _ = refresh_balance().await;
            });
            Ok(())
        }
        Err(e) => {
            let error_msg = format!("Failed to connect to wallet: {}", e);
            *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
            Err(error_msg)
        }
    }
}
/// Disconnect from NWC
/// If preserve_storage is true, the stored URI is kept for reconnection
pub fn disconnect_nwc(preserve_storage: bool) {
    *NWC_CLIENT.write() = None;
    *NWC_STATUS.write() = ConnectionStatus::Disconnected;
    *NWC_BALANCE.write() = None;
    if !preserve_storage {
        delete_nwc_uri_secure();
        delete_nwc_uri();
    }
    log::info!("Disconnected from NWC wallet");
}
/// Restore NWC connection from persistent storage
pub async fn restore_connection() {
    let secure_uri = load_nwc_uri_secure();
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
/// Generate a Lightning invoice via NWC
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
