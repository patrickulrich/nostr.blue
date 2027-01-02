//! Unified signer management for all authentication methods
use std::fmt;
use std::pin::Pin;
use std::future::Future;

use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr::event::{Event, UnsignedEvent};
use nostr::key::{AsyncGetPublicKey, Keys, PublicKey};
use nostr::nips::nip04::AsyncNip04;
use nostr::nips::nip44::AsyncNip44;
use nostr::event::AsyncSignEvent;
#[cfg(feature = "mobile_platform")]
use crate::platform::Nip55Signer;
#[cfg(target_family = "wasm")]
use nostr_browser_signer::BrowserSigner;
use nostr_connect::client::NostrConnect;
use nostr_sdk::authenticator::Authenticator;
use nostr_sdk::error::Error as SdkError;
use nostr::types::url::RelayUrl;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Composite signer abstraction over nostr 0.45's decomposed signing traits.
///
/// The SDK removed `NostrSigner` in favor of `AsyncGetPublicKey`,
/// `AsyncSignEvent`, `AsyncNip44` and `AsyncNip04`. All nostr.blue backends
/// implement those four traits; this supertrait (with a blanket impl) gives
/// the app a single `Arc<dyn BlueSigner>` object again. Errors are normalized
/// to `String`, matching how every call site already formats them.
#[async_trait::async_trait]
pub trait BlueSigner: Send + Sync {
    async fn get_public_key(&self) -> Result<PublicKey, String>;
    async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event, String>;
    async fn nip44_encrypt(&self, key: &PublicKey, plaintext: &str) -> Result<String, String>;
    async fn nip44_decrypt(&self, key: &PublicKey, payload: &str) -> Result<String, String>;
    async fn nip04_decrypt(&self, key: &PublicKey, payload: &str) -> Result<String, String>;
}

#[async_trait::async_trait]
impl<T> BlueSigner for T
where
    T: AsyncGetPublicKey + AsyncSignEvent + AsyncNip44 + AsyncNip04 + Sync,
{
    async fn get_public_key(&self) -> Result<PublicKey, String> {
        self.get_public_key_async().await.map_err(|e| e.to_string())
    }
    async fn sign_event(&self, mut unsigned: UnsignedEvent) -> Result<Event, String> {
        // NIP-OA: automatically attach a verified, non-expired owner-to-agent `["auth", ...]`
        // tag onto NIP-42 relay authentication (`kind 22242`) events before signing.
        if unsigned.kind == nostr::event::Kind::Authentication
            && !unsigned.tags.iter().any(|t| t.kind() == "auth")
            && let Some(auth_tag) =
                crate::stores::social::agent_attestation_store::current_valid_auth_tag_for_signer(
                    &unsigned.pubkey.to_hex(),
                    unsigned.created_at.as_secs(),
                    unsigned.kind.as_u16(),
                )
        {
            unsigned.tags.push(auth_tag);
            unsigned.id = None;
        }
        self.sign_event_async(unsigned).await.map_err(|e| e.to_string())
    }
    async fn nip44_encrypt(&self, key: &PublicKey, plaintext: &str) -> Result<String, String> {
        self.nip44_encrypt_async(key, plaintext)
            .await
            .map_err(|e| e.to_string())
    }
    async fn nip44_decrypt(&self, key: &PublicKey, payload: &str) -> Result<String, String> {
        self.nip44_decrypt_async(key, payload)
            .await
            .map_err(|e| e.to_string())
    }
    async fn nip04_decrypt(&self, key: &PublicKey, payload: &str) -> Result<String, String> {
        self.nip04_decrypt_async(key, payload)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Structured classification of NIP-59 gift-wrap unwrap failures so the
/// cache distinguishes permanent structural/cryptographic errors (never retry)
/// from transient external-signer timeouts or dismissed prompts (exponential backoff).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnwrapError {
    Permanent(String),
    Transient(String),
}

impl fmt::Display for UnwrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permanent(msg) | Self::Transient(msg) => f.write_str(msg),
        }
    }
}

/// Whether the currently attached signer is a deterministic local `Keys` signer
/// (no user permission prompt or remote NIP-46 network I/O).
pub fn is_active_signer_local() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    matches!(get_signer(), Some(SignerType::Keys(_)))
}

/// Result of unwrapping a NIP-59 gift wrap while preserving the exact decrypted
/// `seal_json` and `rumor_json` strings produced during the two NIP-44 calls.
///
/// Forwarding `(seal_json, rumor_json)` into MDK's `NostrInboxSealer` via a
/// pre-decrypted signer lets MDK run 100% of its `kind 442` / `444` / `1159`
/// verification without prompting NIP-07 / NIP-46 / NIP-55 signers a second time.
#[derive(Clone, Debug)]
pub struct UnwrappedGiftWithRaw {
    pub unwrapped: nostr::nips::nip59::UnwrappedGift,
    pub seal_json: String,
    pub rumor_json: String,
}

/// Unwrap and validate a NIP-59 gift wrap event with typed error classification,
/// returning both the verified [`UnwrappedGift`] and the raw decrypted JSON
/// strings (`seal_json`, `rumor_json`) using the exact same two NIP-44 decrypt calls.
pub async fn unwrap_gift_wrap_typed_with_raw(
    signer: &dyn BlueSigner,
    gift_wrap: &Event,
    is_local_deterministic_signer: bool,
) -> Result<UnwrappedGiftWithRaw, UnwrapError> {
    use nostr::event::Kind;
    let classify_decrypt = |e: String| {
        if is_local_deterministic_signer {
            UnwrapError::Permanent(e)
        } else {
            UnwrapError::Transient(e)
        }
    };
    if gift_wrap.kind != Kind::GiftWrap {
        return Err(UnwrapError::Permanent(format!(
            "not a gift wrap event: kind {}",
            gift_wrap.kind
        )));
    }
    gift_wrap
        .verify()
        .map_err(|e| UnwrapError::Permanent(e.to_string()))?;
    let seal_json = signer
        .nip44_decrypt(&gift_wrap.pubkey, &gift_wrap.content)
        .await
        .map_err(classify_decrypt)?;
    let seal: Event =
        serde_json::from_str(&seal_json).map_err(|e| UnwrapError::Permanent(e.to_string()))?;
    if seal.kind != Kind::Seal {
        return Err(UnwrapError::Permanent(format!(
            "inner seal has wrong kind: {}",
            seal.kind
        )));
    }
    // NIP-59 seals normally carry no tags, but some clients attach a NIP-40
    // `["expiration", ...]` tag to disappearing DM seals. Tolerate `expiration`
    // while rejecting any other unexpected tag, and reject expired seals.
    if seal.tags.iter().any(|t| t.kind() != "expiration") {
        return Err(UnwrapError::Permanent(
            "NIP-59 seal must not carry non-expiration tags".to_string(),
        ));
    }
    if nostrblue_protocol::event::is_event_expired_at(&seal, crate::platform::timestamp::now_secs())
    {
        return Err(UnwrapError::Permanent(
            "NIP-59 seal has expired (NIP-40)".to_string(),
        ));
    }
    seal.verify()
        .map_err(|e| UnwrapError::Permanent(e.to_string()))?;
    let rumor_json = signer
        .nip44_decrypt(&seal.pubkey, &seal.content)
        .await
        .map_err(classify_decrypt)?;
    let rumor_val: serde_json::Value = serde_json::from_str(&rumor_json)
        .map_err(|e| UnwrapError::Permanent(e.to_string()))?;
    if rumor_val.get("sig").is_some_and(|v| !v.is_null()) {
        return Err(UnwrapError::Permanent(
            "NIP-59 inner rumor must be unsigned (unexpected 'sig' field)".to_string(),
        ));
    }
    let mut rumor: UnsignedEvent = serde_json::from_value(rumor_val)
        .map_err(|e| UnwrapError::Permanent(e.to_string()))?;
    rumor
        .verify_id()
        .map_err(|e| UnwrapError::Permanent(format!("rumor id verification failed: {}", e)))?;
    // `verify_id()` succeeds when `rumor.id` is `None`; compute it so downstream
    // deduplication always keys by the canonical rumor ID rather than the outer wrap ID.
    rumor.ensure_id();
    if rumor.pubkey != seal.pubkey {
        return Err(UnwrapError::Permanent(
            "gift wrap sender mismatch: rumor pubkey != seal pubkey".to_string(),
        ));
    }
    Ok(UnwrappedGiftWithRaw {
        unwrapped: nostr::nips::nip59::UnwrappedGift {
            sender: seal.pubkey,
            rumor,
        },
        seal_json,
        rumor_json,
    })
}

/// Unwrap and validate a NIP-59 gift wrap event with typed error classification.
pub async fn unwrap_gift_wrap_typed(
    signer: &dyn BlueSigner,
    gift_wrap: &Event,
    is_local_deterministic_signer: bool,
) -> Result<nostr::nips::nip59::UnwrappedGift, UnwrapError> {
    unwrap_gift_wrap_typed_with_raw(signer, gift_wrap, is_local_deterministic_signer)
        .await
        .map(|w| w.unwrapped)
}

/// Unwrap and validate a NIP-59 gift wrap event using the unified [`BlueSigner`].
#[allow(dead_code)]
pub async fn unwrap_gift_wrap(
    signer: &dyn BlueSigner,
    gift_wrap: &Event,
) -> Result<nostr::nips::nip59::UnwrappedGift, String> {
    unwrap_gift_wrap_typed(signer, gift_wrap, is_active_signer_local())
        .await
        .map_err(|e| e.to_string())
}

/// Wrap a rumor (NIP-59) for `receiver` using the unified [`BlueSigner`].
///
/// The same steps as the SDK's `GiftWrapBuilder::finalize_async`, which is
/// off limits here: it wants the `Async*` traits, and `dyn BlueSigner`
/// cannot implement them without colliding with its own blanket impl. The
/// seal — the rumor JSON, encrypted to the receiver and signed by the
/// sender's main key at a randomized past timestamp — is wrapped in an
/// event signed by a fresh one-time key, so relays see neither the sender
/// nor the content. Replaces the per-backend matches the DM and shop paths
/// each carried.
/// Wrap a rumor into a NIP-59 gift wrap (kind 1059) using any `BlueSigner`,
/// returning both the outer kind-1059 gift wrap AND the signed kind-13 seal so
/// callers that need reactive NIP-13 PoW re-wrapping can re-wrap the seal with
/// a fresh ephemeral key without prompting the account signer again.
pub async fn gift_wrap_with_seal(
    signer: &dyn BlueSigner,
    receiver: PublicKey,
    mut rumor: UnsignedEvent,
) -> Result<(Event, Event), String> {
    use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind};
    use nostr::nips::nip44;
    // Exactly what the receiver will parse: the JSON, with its event id.
    rumor.ensure_id();
    // NIP-59 requires `seal.pubkey == rumor.pubkey`. Reusing `rumor.pubkey`
    // avoids K+1 redundant `signer.get_public_key()` round-trips on NIP-46,
    // NIP-55, and NIP-07 signers when fanning out NIP-17 DMs.
    let sender_pubkey = rumor.pubkey;
    let seal_content = signer.nip44_encrypt(&receiver, &rumor.as_json()).await?;
    let seal_unsigned = EventBuilder::new(Kind::Seal, seal_content)
        .custom_created_at(tweaked_timestamp())
        .finalize_unsigned(sender_pubkey);
    let seal = signer.sign_event(seal_unsigned).await?;
    if seal.pubkey != sender_pubkey {
        return Err(
            "NIP-59 seal pubkey mismatch: active signer pubkey != rumor pubkey".to_string(),
        );
    }

    let one_time = Keys::generate();
    let wrap_content = nip44::encrypt(
        one_time.secret_key(),
        &receiver,
        seal.as_json(),
        nip44::Version::default(),
    )
    .map_err(|e| e.to_string())?;
    let mut wrap_tags = vec![nostr::event::Tag::public_key(receiver)];
    // If the inner rumor carries a NIP-40 disappearing expiration tag, attach an
    // independently jittered, coarsely bucketed expiration tag to each outer gift
    // wrap so relays prune expired envelopes without leaking exact send times or
    // linking recipient and self-copy envelopes.
    if let Some(rumor_exp) = rumor
        .tags
        .iter()
        .find(|t| t.kind() == "expiration")
        .and_then(|t| t.content())
        .and_then(|s| s.parse::<u64>().ok())
    {
        use rand::Rng;
        const BUCKET_SECS: u64 = 6 * 60 * 60;
        let jitter: u64 = rand::thread_rng().gen_range(0..=(48 * 60 * 60));
        let raw_exp = rumor_exp
            .saturating_add(48 * 60 * 60)
            .saturating_add(jitter);
        let outer_exp = raw_exp
            .saturating_add(BUCKET_SECS - 1)
            .saturating_div(BUCKET_SECS)
            .saturating_mul(BUCKET_SECS);
        wrap_tags.push(nostr::event::Tag::expiration(nostr::types::Timestamp::from(
            outer_exp,
        )));
    }
    let gift_wrap = EventBuilder::new(Kind::GiftWrap, wrap_content)
        .tags(wrap_tags)
        .custom_created_at(tweaked_timestamp())
        .finalize(&one_time)
        .map_err(|e| e.to_string())?;
    Ok((gift_wrap, seal))
}

pub async fn gift_wrap(
    signer: &dyn BlueSigner,
    receiver: PublicKey,
    rumor: UnsignedEvent,
) -> Result<Event, String> {
    gift_wrap_with_seal(signer, receiver, rumor)
        .await
        .map(|(wrap, _)| wrap)
}

/// A timestamp randomized into the last two days, to thwart time-analysis
/// of wraps (the SDK's own `tweaked_timestamp`, which is private).
fn tweaked_timestamp() -> nostr::types::Timestamp {
    use rand::Rng;
    let backoff: u64 = rand::thread_rng().gen_range(0..172_800);
    nostr::types::Timestamp::from_secs(
        crate::platform::timestamp::now_secs().saturating_sub(backoff),
    )
}

/// NIP-42 authenticator adapter over [`BlueSigner`].
///
/// `SignerAuthenticator` is generic over the concrete signer type; this
/// adapter lets the rebuilt `Client` authenticate with whichever backend is
/// active behind `Arc<dyn BlueSigner>` while caching the bound [`PublicKey`]
/// so NIP-07 / NIP-46 / NIP-55 signers do not pay an extra `get_public_key()`
/// round-trip on every NIP-42 `AUTH` challenge.
pub struct BlueAuthenticator {
    signer: Arc<dyn BlueSigner>,
    cached_pubkey: tokio::sync::OnceCell<PublicKey>,
}

impl BlueAuthenticator {
    pub fn new(signer: Arc<dyn BlueSigner>, cached_pubkey: Option<PublicKey>) -> Self {
        let cell = match cached_pubkey {
            Some(pk) => tokio::sync::OnceCell::from(pk),
            None => tokio::sync::OnceCell::new(),
        };
        Self {
            signer,
            cached_pubkey: cell,
        }
    }
}

impl fmt::Debug for BlueAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlueAuthenticator").finish()
    }
}

impl Authenticator for BlueAuthenticator {
    fn make_auth_event<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
        challenge: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Event, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            use nostr::event::FinalizeUnsignedEvent;
            use nostr::nips::nip42::ClientAuthentication;
            let public_key = *self
                .cached_pubkey
                .get_or_try_init(|| async {
                    self.signer
                        .get_public_key()
                        .await
                        .map_err(SdkError::other)
                })
                .await?;
            let unsigned = ClientAuthentication::new(challenge, relay_url.clone())
                .finalize_unsigned(public_key);
            let event = self
                .signer
                .sign_event(unsigned)
                .await
                .map_err(SdkError::other)?;
            crate::stores::relay::refusal::record_auth_event_id(relay_url, event.id);
            Ok(event)
        })
    }
}

/// Types of signers supported by the application
#[derive(Debug, Clone)]
pub enum SignerType {
    /// Private key signer (nsec)
    Keys(Keys),
    /// Browser extension signer (NIP-07)
    #[cfg(target_family = "wasm")]
    BrowserExtension(Arc<BrowserSigner>),
    /// Remote signer (NIP-46)
    NostrConnect(Arc<NostrConnect>),
    /// Android signer (NIP-55)
    #[cfg(feature = "mobile_platform")]
    AndroidSigner(Arc<Nip55Signer>),
}

impl SignerType {
    /// Get the public key for this signer (browser extension login).
    #[cfg(target_family = "wasm")]
    pub async fn public_key(&self) -> Result<PublicKey, String> {
        match self {
            SignerType::Keys(keys) => Ok(keys.public_key()),
            #[cfg(target_family = "wasm")]
            SignerType::BrowserExtension(_) => self.as_nostr_signer().get_public_key().await,
            SignerType::NostrConnect(_) => self.as_nostr_signer().get_public_key().await,
            #[cfg(feature = "mobile_platform")]
            SignerType::AndroidSigner(_) => self.as_nostr_signer().get_public_key().await,
        }
    }
    /// Get the signer backend type as a string
    pub fn backend_name(&self) -> &'static str {
        match self {
            SignerType::Keys(_) => "Keys",
            #[cfg(target_family = "wasm")]
            SignerType::BrowserExtension(_) => "Browser Extension",
            SignerType::NostrConnect(_) => "Remote Signer",
            #[cfg(feature = "mobile_platform")]
            SignerType::AndroidSigner(_) => "Android Signer",
        }
    }
    /// Get a reference as `Arc<dyn BlueSigner>`
    pub fn as_nostr_signer(&self) -> Arc<dyn BlueSigner> {
        match self {
            SignerType::Keys(keys) => Arc::new(keys.clone()),
            #[cfg(target_family = "wasm")]
            SignerType::BrowserExtension(signer) => signer.clone(),
            SignerType::NostrConnect(nostr_connect) => nostr_connect.clone(),
            #[cfg(feature = "mobile_platform")]
            SignerType::AndroidSigner(signer) => signer.clone(),
        }
    }
}
/// Persisted signer information for session restoration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignerInfo {
    pub public_key: String,
    pub backend: SignerBackend,
}
/// Signer backend types for persistence
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum SignerBackend {
    Keys,
    #[cfg(target_family = "wasm")]
    BrowserExtension,
    RemoteSigner,
    #[cfg(feature = "mobile_platform")]
    AndroidSigner,
}
/// Global signal for the current signer
pub static CURRENT_SIGNER: GlobalSignal<Option<SignerType>> = Signal::global(|| None);
/// Global signal for signer info (persisted)
pub static SIGNER_INFO: GlobalSignal<Option<SignerInfo>> =
    Signal::global(|| crate::platform::storage::get("signer_info").ok());
/// Set the current signer with an already-known public key (avoids redundant external signer call)
pub async fn set_signer_with_pubkey(
    signer: SignerType,
    public_key: PublicKey,
) -> Result<(), String> {
    let backend = match &signer {
        SignerType::Keys(_) => SignerBackend::Keys,
        #[cfg(target_family = "wasm")]
        SignerType::BrowserExtension(_) => SignerBackend::BrowserExtension,
        SignerType::NostrConnect(_) => SignerBackend::RemoteSigner,
        #[cfg(feature = "mobile_platform")]
        SignerType::AndroidSigner(_) => SignerBackend::AndroidSigner,
    };
    let info = SignerInfo {
        public_key: public_key.to_string(),
        backend,
    };
    crate::platform::storage::set("signer_info", &info)
        .map_err(|e| format!("Failed to persist signer info: {}", e))?;
    // Restore any saved NIP-OA owner-to-agent credential for this account BEFORE
    // `nostr_client::set_signer` rebuilds the client and responds to NIP-42 AUTH.
    crate::stores::social::agent_attestation_store::restore_held_attestation_for_account(
        &public_key.to_hex(),
    );
    *SIGNER_INFO.write() = Some(info);
    *CURRENT_SIGNER.write() = Some(signer);
    Ok(())
}

/// Clear the current signer and remove persisted session
pub fn clear_signer() {
    crate::stores::social::agent_attestation_store::clear_agent_attestation_state();
    let _ = crate::platform::storage::delete("signer_info");
    *SIGNER_INFO.write() = None;
    *CURRENT_SIGNER.write() = None;
}
/// Get the current signer
pub fn get_signer() -> Option<SignerType> {
    CURRENT_SIGNER.read().clone()
}

/// Capability level for signing BIP-174 PSBTs (e.g. NIP-BC Taproot spends/sweeps)
/// with the active Nostr identity signer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PsbtSigningCapability {
    /// Active signer holds local `Keys` (`nsec`) and can sign Taproot inputs directly.
    LocalKey,
    /// Active signer is a NIP-55 external Android signer supporting `sign_psbt`.
    ExternalNip55,
    /// Active signer (NIP-07 browser extension, NIP-46 remote signer, or read-only/unauthenticated)
    /// does not expose local key material or NIP-55 PSBT signing; export the unsigned PSBT instead.
    WatchOnly,
}

fn psbt_signing_capability_for(signer: Option<&SignerType>) -> PsbtSigningCapability {
    match signer {
        Some(SignerType::Keys(_)) => PsbtSigningCapability::LocalKey,
        #[cfg(feature = "mobile_platform")]
        Some(SignerType::AndroidSigner(_)) => PsbtSigningCapability::ExternalNip55,
        #[cfg(target_family = "wasm")]
        Some(SignerType::BrowserExtension(_)) => PsbtSigningCapability::WatchOnly,
        Some(SignerType::NostrConnect(_)) | None => PsbtSigningCapability::WatchOnly,
    }
}

/// Determine how the currently active Nostr signer can sign NIP-BC Taproot PSBTs.
pub fn psbt_signing_capability() -> PsbtSigningCapability {
    if dioxus::core::Runtime::try_current().is_none() {
        return PsbtSigningCapability::WatchOnly;
    }
    let signer = get_signer();
    psbt_signing_capability_for(signer.as_ref())
}

#[cfg(feature = "btc")]
fn export_local_nostr_secret_key_from_signer(
    signer: Option<&SignerType>,
) -> Result<zeroize::Zeroizing<[u8; 32]>, String> {
    match signer {
        Some(SignerType::Keys(keys)) => Ok(zeroize::Zeroizing::new(
            keys.secret_key().to_secret_bytes(),
        )),
        #[cfg(feature = "mobile_platform")]
        Some(SignerType::AndroidSigner(_)) => Err(
            "Active signer is a NIP-55 external Android signer; use external PSBT signing instead of local key export"
                .to_string(),
        ),
        #[cfg(target_family = "wasm")]
        Some(SignerType::BrowserExtension(_)) => Err(
            "Active signer is a NIP-07 browser extension (watch-only for NIP-BC); export the unsigned PSBT instead"
                .to_string(),
        ),
        Some(SignerType::NostrConnect(_)) => Err(
            "Active signer is a NIP-46 remote signer (watch-only for NIP-BC); export the unsigned PSBT instead"
                .to_string(),
        ),
        None => Err("No active local Nostr signer available for NIP-BC signing".to_string()),
    }
}

/// Export the active local Nostr secret key (`nsec`) wrapped in [`zeroize::Zeroizing`]
/// strictly for local NIP-BC BIP-341 Taproot (`bc1p...`) signing/sweeping.
///
/// Succeeds ONLY when the active signer holds local `Keys`; returns an explicit error
/// for external signers (NIP-07, NIP-46, NIP-55) and read-only/unauthenticated sessions
/// so raw secret key bytes are never exposed outside local-key signing.
#[cfg(feature = "btc")]
pub fn export_local_nostr_secret_key_for_nipbc() -> Result<zeroize::Zeroizing<[u8; 32]>, String> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Err("No active local Nostr signer available for NIP-BC signing".to_string());
    }
    let signer_guard = CURRENT_SIGNER.peek();
    export_local_nostr_secret_key_from_signer(signer_guard.as_ref())
}

/// Sign a BIP-174 PSBT via an external signer (NIP-55 external Android signer).
///
/// On non-Android builds or when the active signer is not a NIP-55 external Android
/// signer, returns an explicit error instructing the caller to export the unsigned PSBT
/// instead.
pub async fn sign_psbt_via_external_signer(psbt: &str) -> Result<String, String> {
    #[cfg(feature = "mobile_platform")]
    {
        if dioxus::core::Runtime::try_current().is_none() {
            return Err(
                "External PSBT signing is unavailable without an active NIP-55 external Android signer session; export the unsigned PSBT instead"
                    .to_string(),
            );
        }
        // Clone the `Arc<Nip55Signer>` and release the signal borrow before awaiting IPC.
        let android_signer = match CURRENT_SIGNER.peek().as_ref() {
            Some(SignerType::AndroidSigner(signer)) => Some(signer.clone()),
            _ => None,
        };
        if let Some(signer) = android_signer {
            return signer.sign_psbt(psbt).await.map_err(|e| e.to_string());
        }
        Err(
            "External PSBT signing requires an active NIP-55 external Android signer; export the unsigned PSBT instead"
                .to_string(),
        )
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let _ = psbt;
        Err(
            "External PSBT signing is only supported with a NIP-55 external Android signer; export the unsigned PSBT instead"
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
    use nostr::nips::nip44::{self, Version};

    fn make_wrap(receiver: &Keys, seal: &Event) -> Event {
        let ephemeral = Keys::generate();
        let encrypted_seal = nip44::encrypt(
            ephemeral.secret_key(),
            &receiver.public_key(),
            seal.as_json(),
            Version::V2,
        )
        .unwrap();
        EventBuilder::new(Kind::GiftWrap, encrypted_seal)
            .tag(Tag::public_key(receiver.public_key()))
            .finalize(&ephemeral)
            .unwrap()
    }

    #[tokio::test]
    async fn unwrap_gift_wrap_accepts_valid_nip59_envelope() {
        let sender = Keys::generate();
        let receiver = Keys::generate();
        let rumor = EventBuilder::new(Kind::PrivateDirectMessage, "hello")
            .tag(Tag::public_key(receiver.public_key()))
            .finalize_unsigned(sender.public_key());
        let wrapped = gift_wrap(&sender, receiver.public_key(), rumor)
            .await
            .unwrap();
        let unwrapped = unwrap_gift_wrap(&receiver, &wrapped).await.unwrap();
        assert_eq!(unwrapped.sender, sender.public_key());
        assert_eq!(unwrapped.rumor.content, "hello");
    }

    #[tokio::test]
    async fn unwrap_gift_wrap_rejects_wrong_seal_kind() {
        let sender = Keys::generate();
        let receiver = Keys::generate();
        let rumor = EventBuilder::new(Kind::PrivateDirectMessage, "smuggled")
            .tag(Tag::public_key(receiver.public_key()))
            .finalize_unsigned(sender.public_key());
        let encrypted_rumor = nip44::encrypt(
            sender.secret_key(),
            &receiver.public_key(),
            rumor.as_json(),
            Version::V2,
        )
        .unwrap();
        // Smuggle a Kind::TextNote instead of Kind::Seal.
        let fake_seal = EventBuilder::new(Kind::TextNote, encrypted_rumor)
            .finalize(&sender)
            .unwrap();
        let wrap = make_wrap(&receiver, &fake_seal);
        let err = unwrap_gift_wrap(&receiver, &wrap)
            .await
            .expect_err("non-seal inner kind must be rejected");
        assert!(err.contains("wrong kind"), "{err}");
    }

    #[tokio::test]
    async fn unwrap_gift_wrap_rejects_tagged_seal() {
        let sender = Keys::generate();
        let receiver = Keys::generate();
        let rumor = EventBuilder::new(Kind::PrivateDirectMessage, "tagged")
            .tag(Tag::public_key(receiver.public_key()))
            .finalize_unsigned(sender.public_key());
        let encrypted_rumor = nip44::encrypt(
            sender.secret_key(),
            &receiver.public_key(),
            rumor.as_json(),
            Version::V2,
        )
        .unwrap();
        let tagged_seal = EventBuilder::new(Kind::Seal, encrypted_rumor)
            .tag(Tag::public_key(receiver.public_key()))
            .finalize(&sender)
            .unwrap();
        let wrap = make_wrap(&receiver, &tagged_seal);
        let err = unwrap_gift_wrap(&receiver, &wrap)
            .await
            .expect_err("tagged seal must be rejected per NIP-59");
        assert!(err.contains("must not carry non-expiration tags"), "{err}");

        // Live NIP-40 expiration tag on kind-13 seal is accepted for interop
        // with disappearing DM senders, while an expired seal is rejected.
        let encrypted_rumor_2 = nip44::encrypt(
            sender.secret_key(),
            &receiver.public_key(),
            rumor.as_json(),
            Version::V2,
        )
        .unwrap();
        let future_exp = crate::platform::timestamp::now_secs() + 3_600;
        let live_exp_seal = EventBuilder::new(Kind::Seal, encrypted_rumor_2.clone())
            .tag(Tag::expiration(nostr::types::Timestamp::from(future_exp)))
            .finalize(&sender)
            .unwrap();
        let live_wrap = make_wrap(&receiver, &live_exp_seal);
        let unwrapped = unwrap_gift_wrap(&receiver, &live_wrap)
            .await
            .expect("live NIP-40 expiration tag on seal must be tolerated");
        assert_eq!(unwrapped.rumor.content, "tagged");

        let expired_seal = EventBuilder::new(Kind::Seal, encrypted_rumor_2)
            .tag(Tag::expiration(nostr::types::Timestamp::from(1_000)))
            .finalize(&sender)
            .unwrap();
        let expired_wrap = make_wrap(&receiver, &expired_seal);
        let exp_err = unwrap_gift_wrap(&receiver, &expired_wrap)
            .await
            .expect_err("expired NIP-40 seal must be rejected");
        assert!(exp_err.contains("expired"), "{exp_err}");
    }

    #[tokio::test]
    async fn unwrap_gift_wrap_rejects_tampered_rumor_id() {
        let sender = Keys::generate();
        let receiver = Keys::generate();
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, "original")
            .tag(Tag::public_key(receiver.public_key()))
            .finalize_unsigned(sender.public_key());
        rumor.ensure_id();
        // Mutate content without recomputing id.
        rumor.content = "tampered".to_string();
        let encrypted_rumor = nip44::encrypt(
            sender.secret_key(),
            &receiver.public_key(),
            rumor.as_json(),
            Version::V2,
        )
        .unwrap();
        let seal = EventBuilder::new(Kind::Seal, encrypted_rumor)
            .finalize(&sender)
            .unwrap();
        let wrap = make_wrap(&receiver, &seal);
        let err = unwrap_gift_wrap(&receiver, &wrap)
            .await
            .expect_err("rumor with tampered id must be rejected");
        assert!(err.contains("rumor id verification failed"), "{err}");
    }

    #[tokio::test]
    async fn gift_wrap_reuses_rumor_pubkey_without_calling_get_public_key() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSigner {
            inner: Keys,
            get_pubkey_calls: AtomicUsize,
        }

        #[async_trait::async_trait]
        impl BlueSigner for CountingSigner {
            async fn get_public_key(&self) -> Result<PublicKey, String> {
                self.get_pubkey_calls.fetch_add(1, Ordering::SeqCst);
                Ok(self.inner.public_key())
            }
            async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event, String> {
                self.inner.sign_event(unsigned).await
            }
            async fn nip44_encrypt(
                &self,
                key: &PublicKey,
                plaintext: &str,
            ) -> Result<String, String> {
                self.inner.nip44_encrypt(key, plaintext).await
            }
            async fn nip44_decrypt(
                &self,
                key: &PublicKey,
                payload: &str,
            ) -> Result<String, String> {
                self.inner.nip44_decrypt(key, payload).await
            }
            async fn nip04_decrypt(
                &self,
                key: &PublicKey,
                payload: &str,
            ) -> Result<String, String> {
                self.inner.nip04_decrypt(key, payload).await
            }
        }

        let sender = CountingSigner {
            inner: Keys::generate(),
            get_pubkey_calls: AtomicUsize::new(0),
        };
        let r1 = Keys::generate();
        let r2 = Keys::generate();
        let rumor = EventBuilder::new(Kind::PrivateDirectMessage, "group hello")
            .tag(Tag::public_key(r1.public_key()))
            .tag(Tag::public_key(r2.public_key()))
            .finalize_unsigned(sender.inner.public_key());

        let (wrap1, seal1) = gift_wrap_with_seal(&sender, r1.public_key(), rumor.clone())
            .await
            .expect("recipient 1 wrap");
        let wrap2 = gift_wrap(&sender, r2.public_key(), rumor.clone())
            .await
            .expect("recipient 2 wrap");
        let self_wrap = gift_wrap(&sender, sender.inner.public_key(), rumor)
            .await
            .expect("self wrap");

        assert_eq!(
            sender.get_pubkey_calls.load(Ordering::SeqCst),
            0,
            "gift_wrap_with_seal must reuse rumor.pubkey instead of calling get_public_key()"
        );
        assert_eq!(seal1.pubkey, sender.inner.public_key());
        assert_eq!(unwrap_gift_wrap(&r1, &wrap1).await.unwrap().rumor.content, "group hello");
        assert_eq!(unwrap_gift_wrap(&r2, &wrap2).await.unwrap().rumor.content, "group hello");
        assert_eq!(
            unwrap_gift_wrap(&sender.inner, &self_wrap).await.unwrap().rumor.content,
            "group hello"
        );
    }

    #[test]
    fn psbt_signing_capability_classifies_signer_variants() {
        assert_eq!(
            psbt_signing_capability_for(None),
            PsbtSigningCapability::WatchOnly
        );
        assert_eq!(
            psbt_signing_capability(),
            PsbtSigningCapability::WatchOnly
        );

        let keys = Keys::generate();
        assert_eq!(
            psbt_signing_capability_for(Some(&SignerType::Keys(keys))),
            PsbtSigningCapability::LocalKey
        );

        #[cfg(feature = "mobile_platform")]
        {
            let nip55 = Arc::new(Nip55Signer::new(
                Keys::generate().public_key(),
                Nip55Signer::default_package().to_string(),
            ));
            assert_eq!(
                psbt_signing_capability_for(Some(&SignerType::AndroidSigner(nip55))),
                PsbtSigningCapability::ExternalNip55
            );
        }
    }

    #[cfg(feature = "btc")]
    #[test]
    fn export_local_nostr_secret_key_for_nipbc_only_allows_local_keys() {
        let keys = Keys::generate();
        let expected = keys.secret_key().to_secret_bytes();
        let exported = export_local_nostr_secret_key_from_signer(Some(&SignerType::Keys(keys)))
            .expect("local Keys must export secret bytes for NIP-BC");
        assert_eq!(*exported, expected);

        assert!(export_local_nostr_secret_key_from_signer(None).is_err());
        assert!(export_local_nostr_secret_key_for_nipbc().is_err());

        #[cfg(feature = "mobile_platform")]
        {
            let nip55 = Arc::new(Nip55Signer::new(
                Keys::generate().public_key(),
                Nip55Signer::default_package().to_string(),
            ));
            let err =
                export_local_nostr_secret_key_from_signer(Some(&SignerType::AndroidSigner(nip55)))
                    .expect_err("NIP-55 external Android signer must never export local nsec");
            assert!(err.contains("NIP-55"), "{err}");
        }
    }

    #[tokio::test]
    async fn sign_psbt_via_external_signer_errors_when_unavailable() {
        let err = sign_psbt_via_external_signer("cHNidP8=")
            .await
            .expect_err("external PSBT signing must error without an active NIP-55 session");
        assert!(err.contains("unsigned PSBT"), "{err}");
    }
}
