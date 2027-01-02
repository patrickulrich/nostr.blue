use super::*;
use crate::stores::nostr_client;
use crate::stores::signer::{set_signer_with_pubkey, SignerType};
use dioxus::signals::ReadableExt;
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip19::ToBech32;
use nostr_connect::client::NostrConnect;
use std::sync::Arc;
use std::time::Duration;

/// Thread-safe watch channels for NIP-46 `auth_url` challenges and non-destructive
/// bunker reconnect prompts (safe to emit from tokio worker threads).
static NIP46_AUTH_URL_WATCH: std::sync::OnceLock<tokio::sync::watch::Sender<Option<String>>> =
    std::sync::OnceLock::new();
static BUNKER_RECONNECT_WATCH: std::sync::OnceLock<tokio::sync::watch::Sender<Option<String>>> =
    std::sync::OnceLock::new();

pub(super) fn nip46_auth_url_tx() -> &'static tokio::sync::watch::Sender<Option<String>> {
    NIP46_AUTH_URL_WATCH.get_or_init(|| tokio::sync::watch::channel(None).0)
}

pub(super) fn bunker_reconnect_tx() -> &'static tokio::sync::watch::Sender<Option<String>> {
    BUNKER_RECONNECT_WATCH.get_or_init(|| tokio::sync::watch::channel(None).0)
}

pub fn subscribe_nip46_auth_url() -> tokio::sync::watch::Receiver<Option<String>> {
    nip46_auth_url_tx().subscribe()
}

pub fn clear_nip46_auth_url() {
    let _ = nip46_auth_url_tx().send(None);
}

pub fn subscribe_bunker_reconnect_error() -> tokio::sync::watch::Receiver<Option<String>> {
    bunker_reconnect_tx().subscribe()
}

pub fn set_bunker_reconnect_error(err: Option<String>) {
    let _ = bunker_reconnect_tx().send(err);
}

/// NIP-46 `auth_url` challenge handler: validates strict `https://`/`http://`
/// scheme and surfaces the URL to the UI overlay so the user can authorize.
#[derive(Debug, Clone)]
struct BlueAuthUrlHandler;

impl nostr_connect::prelude::AuthUrlHandler for BlueAuthUrlHandler {
    fn on_auth_url(
        &self,
        auth_url: nostr::types::Url,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), nostr_connect::error::Error>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let url_str = auth_url.as_str();
            if crate::utils::validation::is_valid_http_url(url_str) {
                log::info!("NIP-46 remote signer requested auth_url confirmation");
                let _ = nip46_auth_url_tx().send(Some(url_str.to_string()));
                Ok(())
            } else {
                log::warn!("Rejected unsafe NIP-46 auth_url scheme");
                Err(nostr_connect::error::Error::other(
                    "Rejected non-HTTP(S) NIP-46 auth_url",
                ))
            }
        })
    }
}

/// Retry reconnecting to the saved NIP-46 bunker without discarding credentials.
pub async fn retry_bunker_reconnect() -> Result<(), String> {
    let bunker_uri = crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI)
        .map_err(|_| "No saved bunker URI found".to_string())?;
    let app_keys_str = crate::utils::zeroize_string::ZeroizeString(
        match crate::platform::secure_storage::lookup_or_migrate(STORAGE_KEY_APP_KEYS) {
            crate::platform::secure_storage::SecretLookup::Found(v) => v,
            crate::platform::secure_storage::SecretLookup::NotFound => {
                return Err("No saved bunker app keys found".to_string());
            }
            crate::platform::secure_storage::SecretLookup::Error(err) => {
                let msg = format!("Secure storage temporarily unavailable: {err}");
                set_bunker_reconnect_error(Some(msg.clone()));
                return Err(msg);
            }
        },
    );
    set_bunker_reconnect_error(None);
    let reconnect_gen = session_generation();
    match restore_nostr_connect(&bunker_uri, &app_keys_str).await {
        Ok((nostr_connect, public_key)) => {
            if !session_current(reconnect_gen) {
                return Err("Session changed during remote signer reconnect".to_string());
            }
            let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
            set_signer_with_pubkey(signer_type.clone(), public_key).await?;
            if !session_current(reconnect_gen) {
                return Err("Session changed during remote signer reconnect".to_string());
            }
            nostr_client::set_signer(signer_type).await?;
            if !session_current(reconnect_gen) {
                return Err("Session changed during remote signer reconnect".to_string());
            }
            write_auth_state(AuthState {
                pubkey: Some(public_key.to_hex()),
                is_authenticated: true,
                login_method: Some(LoginMethod::RemoteSigner),
            });
            run_post_login_init();
            log::info!("Successfully reconnected to remote signer");
            Ok(())
        }
        Err(e) => {
            if session_current(reconnect_gen) {
                set_bunker_reconnect_error(Some(e.clone()));
            }
            Err(e)
        }
    }
}

/// Single NIP-46 transport constructor: guarantees native SOCKS5/Tor proxy
/// options and [`BlueAuthUrlHandler`] are attached identically across every
/// remote signer flow (`restore`, `bunker://`, `nostrconnect://` QR, and proxy reapply).
pub(super) fn build_nostr_connect(
    uri: nostr::nips::nip46::NostrConnectUri,
    app_keys: Keys,
    timeout: Duration,
) -> Result<NostrConnect, nostr_connect::error::Error> {
    let relay_opts = Some(nostr_client::active_relay_options_with_proxy());
    let mut nostr_connect = NostrConnect::new(uri, app_keys, timeout, relay_opts)?;
    nostr_connect.auth_url_handler(BlueAuthUrlHandler);
    Ok(nostr_connect)
}

/// Restore NostrConnect instance from stored credentials with an explicit timeout (`D10`).
pub(super) async fn restore_nostr_connect_with_timeout(
    bunker_uri: &str,
    app_keys_str: &str,
    timeout: Duration,
) -> Result<(NostrConnect, PublicKey), String> {
    let uri = nostr::nips::nip46::NostrConnectUri::parse(bunker_uri)
        .map_err(|e| format!("Invalid stored bunker URI: {}", e))?;
    let app_keys =
        Keys::parse(app_keys_str).map_err(|e| format!("Invalid stored app keys: {}", e))?;
    let nostr_connect = build_nostr_connect(uri, app_keys, timeout)
        .map_err(|e| format!("Failed to reconnect: {}", e))?;
    use nostr::key::AsyncGetPublicKey;
    let public_key = nostr_connect
        .get_public_key_async()
        .await
        .map_err(|e| format!("Remote signer not responding: {}", e))?;
    Ok((nostr_connect, public_key))
}

/// Restore NostrConnect instance from stored credentials (explicit user-initiated 120s timeout).
pub(super) async fn restore_nostr_connect(
    bunker_uri: &str,
    app_keys_str: &str,
) -> Result<(NostrConnect, PublicKey), String> {
    restore_nostr_connect_with_timeout(bunker_uri, app_keys_str, Duration::from_secs(120)).await
}

/// Default NIP-46 relay for client-initiated `nostrconnect://` QR pairing.
pub const DEFAULT_NIP46_RELAY: &str = "wss://relay.nsec.app";

/// Begin a client-initiated NIP-46 (`nostrconnect://`) pairing session.
///
/// Generates fresh ephemeral transport keys and a random secret, returning the
/// shareable `nostrconnect://` URI (for QR code display) and the live
/// `NostrConnect` handle to pass to [`complete_nostr_connect_pairing`].
pub fn start_nostr_connect_qr_pairing(
    relay_url: Option<&str>,
) -> Result<(String, NostrConnect), String> {
    let app_keys = Keys::generate();
    let relay = nostr::types::url::RelayUrl::parse(relay_url.unwrap_or(DEFAULT_NIP46_RELAY))
        .map_err(|e| format!("Invalid NIP-46 relay URL: {e}"))?;
    let mut secret_bytes = zeroize::Zeroizing::new([0u8; 16]);
    getrandom::getrandom(&mut *secret_bytes)
        .map_err(|e| format!("Failed to generate NIP-46 secret: {e}"))?;
    let secret = hex::encode(*secret_bytes);
    let app_url = nostr::types::Url::parse("https://nostr.blue").ok();
    let uri = nostr::nips::nip46::NostrConnectUri::Client {
        public_key: app_keys.public_key(),
        relays: vec![relay],
        metadata: nostr::nips::nip46::NostrConnectMetadata {
            name: "nostr.blue".to_string(),
            url: app_url,
            description: None,
            icons: None,
        },
        secret,
    };
    let uri_string = uri.to_string();
    let nostr_connect = build_nostr_connect(uri, app_keys, Duration::from_secs(180))
        .map_err(|e| format!("Failed to initialize NIP-46 client pairing: {e}"))?;
    Ok((uri_string, nostr_connect))
}

/// Finalize any NIP-46 pairing (`bunker://` or `nostrconnect://`), persisting
/// only the secret-stripped bunker URI and storing the fresh transport key in
/// platform secure storage.
pub async fn complete_nostr_connect_pairing(nostr_connect: NostrConnect) -> Result<(), String> {
    complete_nostr_connect_pairing_with_cancel(nostr_connect, || false).await
}

/// Same as [`complete_nostr_connect_pairing`], but polls `is_cancelled` before
/// mutating credentials or active auth state so a cancelled QR pairing never
/// hijacks the session after the user closes the modal or logs in another way.
pub async fn complete_nostr_connect_pairing_with_cancel(
    nostr_connect: NostrConnect,
    is_cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    use nostr::key::AsyncGetPublicKey;
    let pre_gen = session_generation();
    let public_key = nostr_connect
        .get_public_key_async()
        .await
        .map_err(|e| format!("Failed to get public key from remote signer: {e}"))?;
    if is_cancelled() || !session_current(pre_gen) {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    let pubkey_str = public_key.to_hex();
    // Always persist the secret-stripped bunker URI so one-time pairing
    // secrets are never written to disk or replayed on reconnect.
    let clean_bunker_uri = nostr_connect
        .bunker_uri()
        .await
        .map(|u| u.to_string())
        .map_err(|e| format!("Failed to construct clean bunker URI: {e}"))?;
    if is_cancelled() || !session_current(pre_gen) {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    prepare_for_login_transition(&pubkey_str, LoginMethod::RemoteSigner, false).await;
    let login_gen = session_generation();
    if is_cancelled() {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    ensure_desktop_fallback_vault_unlocked(login_gen).await?;
    if is_cancelled() || !session_current(login_gen) {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    crate::platform::storage::set(STORAGE_KEY_BUNKER_URI, &clean_bunker_uri)
        .map_err(|e| format!("Failed to store bunker URI: {e}"))?;
    let app_keys_bech32 = crate::utils::zeroize_string::ZeroizeString(
        nostr_connect
            .local_keys()
            .secret_key()
            .to_bech32()
            .map_err(|e| format!("Failed to convert app keys: {e}"))?,
    );
    crate::platform::secure_storage::set_secret_async(STORAGE_KEY_APP_KEYS, &app_keys_bech32)
        .await
        .map_err(|e| format!("Failed to store app keys in secure storage: {e}"))?;
    if is_cancelled() || !session_current(login_gen) {
        return Err("NIP-46 pairing was cancelled".to_string());
    }
    let _ = crate::platform::storage::delete(STORAGE_KEY_APP_KEYS);
    crate::platform::storage::set(STORAGE_KEY_METHOD, "remote_signer")
        .map_err(|e| format!("Failed to store login method: {e}"))?;
    crate::platform::storage::set(STORAGE_KEY_NPUB, &pubkey_str)
        .map_err(|e| format!("Failed to store public key: {e}"))?;
    set_bunker_reconnect_error(None);
    clear_nip46_auth_url();
    let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
    set_signer_with_pubkey(signer_type.clone(), public_key).await?;
    if !session_current(login_gen) {
        return Err("Session changed during NIP-46 pairing".to_string());
    }
    nostr_client::set_signer(signer_type).await?;
    if !session_current(login_gen) {
        return Err("Session changed during NIP-46 pairing".to_string());
    }
    write_auth_state(AuthState {
        pubkey: Some(pubkey_str.clone()),
        is_authenticated: true,
        login_method: Some(LoginMethod::RemoteSigner),
    });
    log::info!(
        "Successfully logged in via remote signer with pubkey: {}",
        pubkey_str
    );
    run_post_login_init();
    Ok(())
}

/// Resolve the active NIP-46 transport App Public Key (`npub1...`) for display
/// and copy in Settings → Account.
///
/// Prefers `nostr_connect.local_keys().public_key()` from the live
/// `SignerType::NostrConnect` session when connected, falling back to
/// `ZeroizeString`-wrapped `secure_storage` (or legacy plain `storage`) only
/// when disconnected.
pub fn get_remote_signer_app_npub() -> Option<String> {
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(SignerType::NostrConnect(nc)) =
            crate::stores::signer::CURRENT_SIGNER.peek().as_ref()
    {
        return nc.local_keys().public_key().to_bech32().ok();
    }
    let raw = crate::platform::secure_storage::get_secret(STORAGE_KEY_APP_KEYS)
        .or_else(|| crate::platform::storage::get::<String>(STORAGE_KEY_APP_KEYS).ok())?;
    let app_keys_str = crate::utils::zeroize_string::ZeroizeString(raw);
    let keys = Keys::parse(&app_keys_str).ok()?;
    keys.public_key().to_bech32().ok()
}

/// Login with NIP-46 remote signer (`bunker://` URI)
pub async fn login_with_nostr_connect(bunker_uri: &str) -> Result<(), String> {
    log::info!("Logging in with remote signer (NIP-46)...");
    let uri = nostr::nips::nip46::NostrConnectUri::parse(bunker_uri)
        .map_err(|e| format!("Invalid bunker URI: {}", e))?;
    // Fresh transport keypair per pairing (never reuse across accounts/pairings).
    let app_keys = Keys::generate();
    let timeout = Duration::from_secs(120);
    let nostr_connect = build_nostr_connect(uri, app_keys, timeout)
        .map_err(|e| format!("Failed to create connection: {}", e))?;
    complete_nostr_connect_pairing(nostr_connect).await
}

/// Rebuild the active NIP-46 remote signer transport so an updated native
/// SOCKS5/Tor proxy takes effect immediately on the bunker relay connection.
///
/// Shuts down the previous (unproxied) `NostrConnect` pool fail-closed BEFORE
/// attempting to reconnect under the new proxy so clearnet bunker traffic can
/// never leak while reconnecting or on failure. Updates the in-memory signer
/// handle without triggering a duplicate `rebuild_client`; the caller
/// (`settings_store::update_proxy_url`) follows with a single
/// `nostr_client::apply_proxy_change()` that preserves all user NIP-65, DM,
/// local, and indexer relays.
pub async fn reapply_proxy_to_remote_signer() -> Result<(), String> {
    if AUTH_STATE.peek().login_method != Some(LoginMethod::RemoteSigner) {
        return Ok(());
    }
    let generation = session_generation();

    // Fail-closed: detach and shut down the existing pre-proxy `NostrConnect`
    // relay pool BEFORE connecting under the updated proxy.
    let old_nc = match crate::stores::signer::get_signer().or_else(nostr_client::get_signer) {
        Some(SignerType::NostrConnect(nc)) => Some(nc),
        _ => None,
    };
    nostr_client::detach_signer_for_proxy_rebuild();
    if let Some(old_nc) = old_nc {
        (*old_nc).clone().shutdown().await;
    }

    let bunker_uri = match crate::platform::storage::get::<String>(STORAGE_KEY_BUNKER_URI) {
        Ok(uri) => uri,
        Err(e) => {
            let msg = format!("Missing stored bunker URI: {e}");
            if session_current(generation) {
                set_bunker_reconnect_error(Some(msg.clone()));
            }
            return Err(msg);
        }
    };
    let app_keys_str = match crate::platform::secure_storage::get_secret(STORAGE_KEY_APP_KEYS)
        .or_else(|| crate::platform::storage::get::<String>(STORAGE_KEY_APP_KEYS).ok())
    {
        Some(keys) => crate::utils::zeroize_string::ZeroizeString(keys),
        None => {
            let msg = "Missing stored NIP-46 app keys".to_string();
            if session_current(generation) {
                set_bunker_reconnect_error(Some(msg.clone()));
            }
            return Err(msg);
        }
    };

    let (nostr_connect, public_key) = match restore_nostr_connect_with_timeout(
        &bunker_uri,
        &app_keys_str,
        Duration::from_secs(30),
    )
    .await
    {
        Ok(res) => res,
        Err(e) => {
            if session_current(generation) {
                set_bunker_reconnect_error(Some(e.clone()));
            }
            return Err(e);
        }
    };
    if !session_current(generation) {
        nostr_connect.shutdown().await;
        return Ok(());
    }
    set_bunker_reconnect_error(None);
    let signer_type = SignerType::NostrConnect(Arc::new(nostr_connect));
    set_signer_with_pubkey(signer_type.clone(), public_key).await?;
    if !session_current(generation) {
        if let SignerType::NostrConnect(nc) = signer_type {
            (*nc).clone().shutdown().await;
        }
        return Ok(());
    }
    nostr_client::stage_signer_for_proxy_rebuild(signer_type);
    Ok(())
}
