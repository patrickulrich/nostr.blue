//! Ephemeral clients: single-purpose, connected, thrown away.
//!
//! Used for throwaway scopes (NUT-18 payment transports, profile warmup)
//! where the main pool must not be touched. Every hand-rolled
//! `Client::builder().authenticator(...)` + add_relay + connect sequence
//! belongs here instead — 0.45 attaches signers at build time, and these
//! constructions are exactly what the migration broke.
use super::error::Error;
use nostr::key::Keys;
use nostr::types::url::RelayUrl;
use nostr_sdk::authenticator::SignerAuthenticator;
use nostr_sdk::client::Client;
use nostr_sdk::relay::RelayCapabilities;

/// Build a connected single-purpose client.
///
/// - attaches a throwaway `SignerAuthenticator` only when `keys` is `Some`
///   (pass `None` for read-only scopes so the SDK never triggers NIP-42 AUTH)
/// - attaches [`crate::services::admission_policy::EphemeralAdmissionPolicy`]
///   so ephemeral clients never invoke `auth_coordinator` or pop UI prompts
/// - adds every parseable relay URL with the same capability set
///   (READ for listening scopes, WRITE for send-only scopes)
/// - connects before returning
///
/// Fails only when no relay URL parses. The client disconnects when its last
/// reference drops.
pub async fn ephemeral_client(
    keys: Option<Keys>,
    relay_urls: &[String],
    caps: RelayCapabilities,
) -> Result<Client, Error> {
    let mut builder = Client::builder()
        .relay_limits(crate::services::admission_policy::relay_limits())
        .admit_policy(crate::services::admission_policy::EphemeralAdmissionPolicy);
    if let Some(keys) = keys {
        builder = builder.authenticator(SignerAuthenticator::new(keys));
    }
    let client = super::apply_proxy_to_client_builder(builder).build();
    let mut added = 0usize;
    for url in relay_urls {
        let Ok(relay_url) = RelayUrl::parse(url.as_str()) else {
            log::warn!("ephemeral_client: skipping invalid relay URL '{url}'");
            continue;
        };
        match client.add_relay(relay_url).capabilities(caps).await {
            Ok(true) => added += 1,
            Ok(false) => {
                log::debug!("ephemeral_client: relay '{url}' already present in ephemeral pool");
            }
            Err(e) => log::warn!("ephemeral_client: failed to add relay '{url}': {e}"),
        }
    }
    if added == 0 {
        return Err(Error::Relay(
            "no valid relays for ephemeral client".to_string(),
        ));
    }
    client.connect().await;
    Ok(client)
}
