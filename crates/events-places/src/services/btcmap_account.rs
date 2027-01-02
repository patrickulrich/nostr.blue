//! A BTCMap login is local to this device, signer and server. It never enters
//! AppSettings, synced preferences, logs, or a component's rendered props.
use super::places_directory::client;
use crate::{
    platform::secure_storage,
    stores::auth_store,
    utils::{nips::nip19::parse_pubkey, nips::nip98::create_auth_header},
};
use nostr_sdk::prelude::nip98;
use nostrblue_services_api::btcmap::contributions::Account;
use zeroize::Zeroizing;
const KEY: &str = "btcmap_session_v4";

fn owns(account: &Account) -> bool {
    let Some(key) = auth_store::get_pubkey() else {
        return false;
    };
    parse_pubkey(&account.npub).is_some_and(|p| p.to_hex() == key)
}
pub fn account() -> Result<Account, String> {
    let current = client()?;
    let raw = secure_storage::get_secret(KEY)
        .map(Zeroizing::new)
        .ok_or("Connect to BTCMap first")?;
    let account: Account = serde_json::from_str(&raw).map_err(|_| "Reconnect to BTCMap")?;
    if !account.for_server(&current) || !owns(&account) {
        return Err("Connect this account to the current BTCMap server".into());
    }
    Ok(account)
}
pub async fn connect(server: &str) -> Result<String, String> {
    let current = client()?;
    if server != current.base() {
        return Err("BTCMap server changed. Reopen the form.".into());
    }
    if !secure_storage::is_distinct_from_plain_storage() {
        return Err("Secure storage is unavailable on this device".into());
    }
    let generation = auth_store::session_generation();
    let signed = create_auth_header(&current.login_url(), nip98::HttpMethod::POST, None).await?;
    if !auth_store::session_current(generation) || client()? != current {
        return Err("Account or server changed".into());
    }
    let profile_event = async {
        let pk_hex = auth_store::get_pubkey()?;
        let pk = nostr_sdk::prelude::PublicKey::from_hex(&pk_hex).ok()?;
        let filter = nostr_sdk::prelude::Filter::new()
            .kind(nostr_sdk::prelude::Kind::Metadata)
            .author(pk)
            .limit(1);
        let client = crate::stores::nostr_client::get_client()?;
        let events = client.database().query(filter).await.ok()?;
        let latest = events.into_iter().max_by_key(|e| e.created_at)?;
        serde_json::to_value(&latest).ok()
    }
    .await;
    let login = current
        .connect(&signed.signed_url, &signed.header, profile_event.as_ref())
        .await?;
    if !auth_store::session_current(generation) || !owns(&login) || client()? != current {
        return Err("BTCMap returned a different identity or the account changed".into());
    }
    let value =
        Zeroizing::new(serde_json::to_string(&login).map_err(|_| "Could not serialize session")?);
    secure_storage::set_secret_async(KEY, &value).await?;
    if !auth_store::session_current(generation) {
        if secure_storage::get_secret(KEY).as_deref() == Some(value.as_str()) {
            clear().await?
        }
        return Err("Account changed".into());
    }
    Ok(login.username)
}
pub async fn clear() -> Result<(), String> {
    secure_storage::delete_secret_async(KEY).await
}
pub async fn disconnect() -> Result<(), String> {
    let old = account();
    clear().await?;
    if let Ok(old) = old {
        old.disconnect()
            .await
            .map_err(|_| "Disconnected locally. Could not revoke the server session.")?
    }
    Ok(())
}
