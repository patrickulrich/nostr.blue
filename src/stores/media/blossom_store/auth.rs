//! Unified BUD-11 (`kind 24242`) authorization & signing helpers built over
//! `BlueSigner` and `platform::timestamp::now_secs()`.

use bitcoin_hashes::sha256::Hash as Sha256Hash;
use nostr::event::FinalizeEventAsync;
use nostr_blossom::client::BlossomClient;
use nostr_sdk::prelude::{Event, EventBuilder, PublicKey, Timestamp};

use crate::stores::nostr_client;

/// Adapter bridging `BlueSigner` into `nostr`'s `AsyncGetPublicKey + AsyncSignEvent`
/// traits used by `vendor/nostr-blossom`.
pub(crate) struct BlossomSignerAdapter(pub std::sync::Arc<dyn crate::stores::signer::BlueSigner>);

impl std::fmt::Debug for BlossomSignerAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlossomSignerAdapter")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct BlossomAdapterError(pub String);

impl nostr::key::AsyncGetPublicKey for BlossomSignerAdapter {
    type Error = BlossomAdapterError;
    fn get_public_key_async(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PublicKey, Self::Error>> + Send + '_>,
    > {
        Box::pin(async move { self.0.get_public_key().await.map_err(BlossomAdapterError) })
    }
}

impl nostr::event::AsyncSignEvent for BlossomSignerAdapter {
    type Error = BlossomAdapterError;
    fn sign_event_async(
        &self,
        unsigned: nostr::event::UnsignedEvent,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Event, Self::Error>> + Send + '_>,
    > {
        Box::pin(async move { self.0.sign_event(unsigned).await.map_err(BlossomAdapterError) })
    }
}

/// Sign any `EventBuilder` using the active `BlueSigner` (one unified path
/// covering Local Keys, NIP-07, NIP-46, and Android NIP-55).
pub(crate) async fn sign_event_with_active_signer(builder: EventBuilder) -> Result<Event, String> {
    let signer = nostr_client::get_signer().ok_or("Not authenticated. Please sign in.")?;
    let adapter = BlossomSignerAdapter(signer.as_nostr_signer());
    builder
        .finalize_async(&adapter)
        .await
        .map_err(|e| format!("Failed to sign event: {e}"))
}

/// Build an active `BlossomSignerAdapter` for `BlossomClient` methods.
pub(crate) fn active_blossom_signer() -> Result<BlossomSignerAdapter, String> {
    let signer = nostr_client::get_signer().ok_or("Not authenticated. Please sign in.")?;
    Ok(BlossomSignerAdapter(signer.as_nostr_signer()))
}

/// Extract the BUD-11 bare lowercase server domain (`["server", "<domain>"]`)
/// from a Blossom server URL or bare hostname.
pub fn bud11_server_domain(server: &str) -> Option<String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed)
        .or_else(|_| url::Url::parse(&format!("https://{trimmed}")))
        .ok()?;
    parsed.host_str().map(|h| h.to_ascii_lowercase())
}

/// Compute a BUD-11 expiration `Timestamp` offset from `platform::timestamp::now_secs()`.
pub(crate) fn expiration_after_secs(ttl_secs: u64) -> Timestamp {
    Timestamp::from_secs(crate::platform::timestamp::now_secs().saturating_add(ttl_secs))
}

/// Sign a single reusable BUD-11 `upload` `Authorization` header scoped to
/// multiple server domains (`["server", host1]`, `["server", host2]`, ...) and
/// one blob hash (`["x", sha256]`) so uploading + BUD-13 mirroring across
/// multiple servers only prompts external signers once per file.
pub async fn sign_multi_server_upload_header(
    sha256: Sha256Hash,
    servers: &[String],
    content: &str,
) -> Result<reqwest::header::HeaderValue, String> {
    let adapter = active_blossom_signer()?;
    let mut domains: Vec<String> = Vec::new();
    for s in servers {
        if let Some(d) = bud11_server_domain(s)
            && !domains.contains(&d)
        {
            domains.push(d);
        }
    }
    BlossomClient::sign_upload_authorization(
        &adapter,
        sha256,
        domains,
        expiration_after_secs(600),
        content,
    )
    .await
    .map_err(|e| format!("Failed to sign upload authorization: {e}"))
}
