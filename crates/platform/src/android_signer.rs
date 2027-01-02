//! NIP-55 Android Signer
//!
//! Implements `NostrSigner` trait by communicating with external Android
//! signer applications (e.g. Amber) via JNI calls to ContentResolver
//! and Intent-based approval flows.
//!
//! Protocol reference: NIP-55 (Android Signer Application)

use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use universal_time::Instant;

use jni::objects::{JObject, JString, JValue};
use nostr::event::{AsyncSignEvent, Event, Signature, UnsignedEvent};
use nostr::key::{AsyncGetPublicKey, PublicKey};
use nostr::nips::nip04::AsyncNip04;
use nostr::nips::nip44::AsyncNip44;

use super::android_jni::{clear_pending_exception, find_app_class};

/// Local signer error (0.45 removed `nostr::signer::SignerError`).
#[derive(Debug)]
pub struct SignerError(String);

impl fmt::Display for SignerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SignerError {}

impl SignerError {
    pub fn backend<E: fmt::Display>(e: E) -> Self {
        Self(e.to_string())
    }
}

impl From<String> for SignerError {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for SignerError {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

const SIGN_EVENT_REJECTED: &str = "NIP-55 signer rejected sign_event or not pre-approved";
const SIGN_PSBT_REJECTED: &str = "NIP-55 signer rejected sign_psbt or not pre-approved";
const MAX_PSBT_ENCODED_LEN: usize = 2 * 1024 * 1024;
const PSBT_MAGIC: &[u8; 5] = b"psbt\xff";
const PSBT_MAGIC_HEX: &[u8; 10] = b"70736274ff";
const PSBT_MAGIC_BASE64_PREFIX: &str = "cHNidP";
const APPROVAL_POLL_INTERVAL: Duration = Duration::from_millis(500);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(45);

/// Class hosting the Kotlin side of the bridge; every JNI call below goes
/// through one of its `@JvmStatic` methods.
const MAIN_ACTIVITY_CLASS: &str = "dev.dioxus.main.MainActivity";

/// Intent extra carrying the per-operation nonce.
const NONCE_INTENT_EXTRA: &str = "nb_nonce";
/// Byte length of a per-operation nonce (128 bits).
const OPERATION_NONCE_BYTES: usize = 16;
const NONCE_MISMATCH: &str = "NIP-55 signer response nonce mismatch";
const NONCE_MISSING: &str = "NIP-55 signer response is missing its nonce";
/// Whether the responder echoes [`NONCE_INTENT_EXTRA`] back with each
/// result: the Kotlin bridge must expose nonce-aware launch overloads
/// (`launch<Op>Intent(context, pkg, …, nonce)` that `putExtra("nb_nonce",
/// nonce)`), a `pollOperationNonce(context): String?`, and store the nonce
/// of the request each result answers.
///
/// `false` until `android/MainActivity.kt` ships that. While `false` the
/// nonce is not sent, `pollOperationNonce` is not called (invoking a method
/// the bridge does not have raises `NoSuchMethodError` over JNI) and a
/// response without a nonce is accepted — the pre-nonce behavior, so the
/// build stays compatible. Flip it in the same change as the Kotlin side;
/// from then on a response missing its nonce is rejected.
const RESPONSE_NONCE_SUPPORTED: bool = true;

/// Result of polling for a pending Intent result from the signer app.
#[derive(Debug, Clone)]
pub enum IntentPollResult {
    /// The signer returned a public key and package name.
    Ready { pubkey: PublicKey, package: String },
    /// An Intent is currently in flight (user hasn't returned yet).
    InFlight,
    /// No pending result and no Intent in flight.
    None,
    /// The Intent failed or was rejected by the user.
    Error(String),
}

#[derive(Debug, Clone)]
pub enum OperationIntentPollResult {
    Ready {
        result: Option<String>,
        event: Option<String>,
        package: Option<String>,
        rejected: bool,
        /// The `nb_nonce` the responder echoed back with this result: the
        /// nonce of the request it answers. `None` when the responder does
        /// not echo nonces (see [`RESPONSE_NONCE_SUPPORTED`]).
        nonce: Option<String>,
    },
    InFlight,
    None,
    Error(String),
}

enum ForegroundOperation<'a> {
    SignEvent {
        unsigned: UnsignedEvent,
        event_json: &'a str,
        current_user: &'a str,
    },
    SignPsbt {
        psbt: &'a str,
        current_user: &'a str,
    },
    Nip04Encrypt {
        content: &'a str,
        pubkey_hex: &'a str,
        current_user: &'a str,
    },
    Nip04Decrypt {
        content: &'a str,
        pubkey_hex: &'a str,
        current_user: &'a str,
    },
    Nip44Encrypt {
        content: &'a str,
        pubkey_hex: &'a str,
        current_user: &'a str,
    },
    Nip44Decrypt {
        content: &'a str,
        pubkey_hex: &'a str,
        current_user: &'a str,
    },
}

/// NIP-55 Android signer that delegates cryptographic operations
/// to an external signer app via Android's ContentResolver.
pub struct Nip55Signer {
    /// The user's public key (obtained during initial connection)
    public_key: PublicKey,
    /// Package name of the signer app (e.g. "com.greenart7c3.nostrsigner")
    signer_package: String,
}

impl fmt::Debug for Nip55Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nip55Signer")
            .field("public_key", &self.public_key)
            .field("signer_package", &self.signer_package)
            .finish()
    }
}

/// A fresh per-operation nonce: 16 random bytes as lowercase hex.
///
/// It is a correlation id, not a secret — it travels in the Intent to the
/// signer app and back — but 128 random bits make a stale response unable
/// to match a later request by chance.
fn generate_operation_nonce() -> Result<String, SignerError> {
    let mut bytes = [0u8; OPERATION_NONCE_BYTES];
    getrandom::getrandom(&mut bytes).map_err(SignerError::backend)?;
    Ok(hex::encode(bytes))
}

/// Decide whether a polled response belongs to the request that sent
/// `expected`.
///
/// The bridge keeps one in-flight flag and one result slot for every
/// operation type, so a response left over from an earlier request can be
/// polled by a later one (nip04/nip44 results carry nothing to validate
/// against, unlike a signed event). The nonce is what tells them apart:
///
/// * a mismatching nonce is rejected — the responder echoed a nonce, but
///   not ours;
/// * a missing nonce is rejected only when `supported` says the responder
///   echoes nonces, so a bridge that does not is still accepted;
/// * a matching nonce is accepted.
fn validate_response_nonce(
    expected: &str,
    echoed: Option<&str>,
    supported: bool,
) -> Result<(), SignerError> {
    match echoed {
        Some(echoed) if echoed != expected => Err(SignerError::from(NONCE_MISMATCH)),
        Some(_) => Ok(()),
        None if supported => Err(SignerError::from(NONCE_MISSING)),
        None => Ok(()),
    }
}

/// Validate that `psbt` (after trimming surrounding whitespace) is a
/// non-empty, size-bounded BIP-174 PSBT encoded as base64 (`cHNidP...`) or
/// hex (`70736274ff...`) whose raw bytes begin with the `psbt\xff` magic header.
pub fn is_valid_psbt_encoding(psbt: &str) -> bool {
    let trimmed = psbt.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PSBT_ENCODED_LEN {
        return false;
    }

    if trimmed.len() >= PSBT_MAGIC_HEX.len()
        && trimmed.len().is_multiple_of(2)
        && trimmed.as_bytes()[..PSBT_MAGIC_HEX.len()].eq_ignore_ascii_case(PSBT_MAGIC_HEX)
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }

    if trimmed.starts_with(PSBT_MAGIC_BASE64_PREFIX) {
        use base64::{
            Engine as _,
            engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
        };
        if let Ok(decoded) = STANDARD
            .decode(trimmed)
            .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        {
            return decoded.starts_with(PSBT_MAGIC);
        }
    }

    false
}

fn validate_signed_psbt(signed_psbt: &str) -> Result<String, SignerError> {
    let trimmed = signed_psbt.trim();
    if !is_valid_psbt_encoding(trimmed) {
        return Err(SignerError::from(
            "NIP-55 signer returned invalid signed PSBT payload",
        ));
    }
    Ok(trimmed.to_string())
}

/// Pure: map the Kotlin launcher's status string. `Ok(true)` launched,
/// `Ok(false)` another Intent is already pending, `Err` otherwise.
fn classify_launch_result(result: &str) -> Result<bool, String> {
    match result {
        "launched" => Ok(true),
        "already_in_flight" => Ok(false),
        "no_instance" => Err("No Activity instance available".to_string()),
        "not_in_foreground" => Err(
            "App is in background; cannot prompt external NIP-55 signer in foreground".to_string(),
        ),
        "device_locked" => Err(
            "Device is locked; unlock screen before prompting external NIP-55 signer".to_string(),
        ),
        other if other.starts_with("error:") => {
            Err(other.strip_prefix("error:").unwrap_or(other).to_string())
        }
        other => Err(format!("Unexpected result: {}", other)),
    }
}

impl Nip55Signer {
    /// Default package name for Amber signer.
    pub fn default_package() -> &'static str {
        "com.greenart7c3.nostrsigner"
    }

    /// Create a new NIP-55 signer with a known public key and signer package.
    ///
    /// The public key and package name should be obtained from the initial
    /// `get_public_key` intent flow when the user first connects their signer.
    pub fn new(public_key: PublicKey, signer_package: String) -> Self {
        Self {
            public_key,
            signer_package,
        }
    }

    /// Check if a NIP-55 signer application is installed on the device.
    pub fn is_signer_installed() -> bool {
        call_static_bool("isSignerInstalled").unwrap_or(false)
    }

    /// Get package names of all installed NIP-55 signer apps.
    ///
    /// Splits on comma — safe because Android package names are restricted to
    /// `[a-zA-Z0-9_.]` per the Android manifest spec.
    pub fn get_signer_packages() -> Vec<String> {
        call_static_string("getSignerPackages")
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .collect()
    }

    /// Request the user's public key from a signer app via ContentResolver.
    ///
    /// Only succeeds if the user has previously approved this app in the signer.
    /// Returns `None` for first-time connections (Intent-based approval needed).
    ///
    /// Synchronous: a binder round trip into the signer's process, so callers
    /// on the UI task should prefer the login Intent flow.
    pub fn request_public_key(signer_package: &str) -> Option<PublicKey> {
        let hex = call_content_resolver_simple("getPublicKeyViaContentResolver", signer_package)?;
        match PublicKey::parse(&hex) {
            Ok(pk) => Some(pk),
            Err(e) => {
                log::error!("NIP-55 JNI: failed to parse public key '{}': {}", hex, e);
                None
            }
        }
    }

    /// Launch the get_public_key Intent to open the signer app for user approval.
    ///
    /// Returns `Ok(true)` if the Intent was launched, `Ok(false)` if already in flight.
    /// Returns `Err` on failure.
    pub fn launch_get_public_key() -> Result<bool, String> {
        let result = call_static_string("launchGetPublicKey")
            .unwrap_or_else(|| "error:JNI call failed".to_string());

        match result.as_str() {
            "launched" => {
                log::info!("NIP-55: get_public_key Intent launched");
                Ok(true)
            }
            "already_in_flight" => {
                log::info!("NIP-55: Intent already in flight");
                Ok(false)
            }
            "no_instance" => {
                log::error!("NIP-55: no Activity instance available");
                Err("No Activity instance available".to_string())
            }
            other if other.starts_with("error:") => {
                let msg = other.strip_prefix("error:").unwrap_or(other);
                log::error!("NIP-55: launchGetPublicKey error: {}", msg);
                Err(msg.to_string())
            }
            other => {
                log::error!("NIP-55: unexpected launchGetPublicKey result: {}", other);
                Err(format!("Unexpected result: {}", other))
            }
        }
    }

    /// Poll for the result of a previously launched get_public_key Intent.
    pub fn poll_intent_result() -> IntentPollResult {
        // Check if Intent is still in flight
        let in_flight = call_static_bool("isIntentInFlight").unwrap_or(false);
        if in_flight {
            return IntentPollResult::InFlight;
        }

        // Check for error
        if let Some(err) = call_static_string("pollIntentError") {
            log::warn!("NIP-55: Intent error: {}", err);
            return IntentPollResult::Error(err);
        }

        // Check for pubkey result
        if let Some(pubkey_hex) = call_static_string("pollPublicKeyResult") {
            let package = match call_static_string("pollPackageResult") {
                Some(p) => p,
                None => {
                    return IntentPollResult::Error(
                        "No package name returned from signer".to_string(),
                    );
                }
            };
            match PublicKey::parse(&pubkey_hex) {
                Ok(pubkey) => IntentPollResult::Ready { pubkey, package },
                Err(e) => {
                    log::error!(
                        "NIP-55: failed to parse Intent pubkey '{}': {}",
                        pubkey_hex,
                        e
                    );
                    IntentPollResult::Error(format!("Invalid pubkey from signer: {}", e))
                }
            }
        } else {
            IntentPollResult::None
        }
    }

    /// Clear any pending Intent result state.
    pub fn clear_pending_result() {
        call_static_void("clearPendingResult");
        log::debug!("NIP-55: cleared pending Intent state");
    }

    pub fn poll_operation_result() -> OperationIntentPollResult {
        let in_flight = call_static_bool("isIntentInFlight").unwrap_or(false);
        if in_flight {
            return OperationIntentPollResult::InFlight;
        }

        if let Some(err) = call_static_string("pollIntentError") {
            log::warn!("NIP-55: operation Intent error: {}", err);
            return OperationIntentPollResult::Error(err);
        }

        let result = call_static_string("pollOperationResult");
        let event = call_static_string("pollOperationEvent");
        let package = call_static_string("pollOperationPackage");
        let rejected = call_static_string("pollOperationRejected")
            .and_then(|value| value.parse::<bool>().ok());
        // Only asked of a responder that echoes it: an older bridge has no
        // such method.
        let nonce = if RESPONSE_NONCE_SUPPORTED {
            call_static_string("pollOperationNonce")
        } else {
            None
        };

        if result.is_some() || event.is_some() || package.is_some() || rejected.is_some() {
            return OperationIntentPollResult::Ready {
                result,
                event,
                package,
                rejected: rejected.unwrap_or(false),
                nonce,
            };
        }

        OperationIntentPollResult::None
    }

    /// Get the signer package name.
    pub fn signer_package(&self) -> &str {
        &self.signer_package
    }

    /// Sign a BIP-174 PSBT using the connected NIP-55 external Android signer.
    ///
    /// Attempts background signing via `ContentResolver` (`SIGN_PSBT`) first;
    /// if not pre-approved or unsupported via `ContentResolver`, launches a
    /// foreground approval Intent correlated with a fresh 128-bit `nb_nonce`
    /// and strict signer package verification.
    pub async fn sign_psbt(&self, psbt: &str) -> Result<String, SignerError> {
        let trimmed = psbt.trim();
        if !is_valid_psbt_encoding(trimmed) {
            return Err(SignerError::from(
                "Invalid PSBT payload: expected non-empty base64 or hex BIP-174 PSBT within size limit",
            ));
        }

        let package = self.signer_package.clone();
        let current_user = self.public_key.to_hex();

        if let Some(signed_psbt) = call_content_resolver(
            "signPsbtContentResolver",
            &[trimmed, &current_user],
            &package,
        )
        .await
        {
            return validate_signed_psbt(&signed_psbt);
        }

        log::info!(
            "NIP-55: sign_psbt was not pre-approved; requesting exact foreground approval"
        );

        let operation = ForegroundOperation::SignPsbt {
            psbt: trimmed,
            current_user: &current_user,
        };

        self.approve_foreground(&package, operation, |e| {
            format!("{}: {}", SIGN_PSBT_REJECTED, e)
        })
        .await
    }

    fn validate_signed_event(
        unsigned: &UnsignedEvent,
        signed_json: &str,
        current_user: &str,
    ) -> Result<Event, SignerError> {
        let event: Event = serde_json::from_str(signed_json).map_err(SignerError::backend)?;

        if event.pubkey.to_hex() != current_user {
            return Err(SignerError::from("signer pubkey mismatch"));
        }

        if event.kind != unsigned.kind {
            return Err(SignerError::from("signed event payload mismatch: kind"));
        }
        if event.tags != unsigned.tags {
            return Err(SignerError::from("signed event payload mismatch: tags"));
        }
        if event.content != unsigned.content {
            return Err(SignerError::from("signed event payload mismatch: content"));
        }
        if event.created_at != unsigned.created_at {
            return Err(SignerError::from(
                "signed event payload mismatch: created_at",
            ));
        }

        // Defense-in-depth: the field comparisons above pin the semantic
        // payload, but the `id`/`sig` JSON fields still come verbatim from
        // the signer app — verify both before returning the event (the
        // bare-signature path gets this for free via `add_signature`).
        event.verify().map_err(SignerError::backend)?;

        Ok(event)
    }

    fn validate_signature_result(
        unsigned: UnsignedEvent,
        signature_hex: &str,
    ) -> Result<Event, SignerError> {
        let sig = signature_hex
            .parse::<Signature>()
            .map_err(SignerError::backend)?;
        unsigned.add_signature(sig).map_err(SignerError::backend)
    }

    /// Launch the foreground approval Intent for `operation`, tagged with
    /// `nonce` when the responder echoes nonces.
    fn launch_foreground_operation(
        signer_package: &str,
        operation: &ForegroundOperation<'_>,
        nonce: &str,
    ) -> Result<bool, String> {
        let (method, mut string_args): (&str, Vec<&str>) = match operation {
            ForegroundOperation::SignEvent {
                event_json,
                current_user,
                ..
            } => (
                "launchSignEventIntent",
                vec![signer_package, event_json, current_user],
            ),
            ForegroundOperation::SignPsbt { psbt, current_user } => (
                "launchSignPsbtIntent",
                vec![signer_package, psbt, current_user],
            ),
            ForegroundOperation::Nip04Encrypt {
                content,
                pubkey_hex,
                current_user,
            } => (
                "launchNip04EncryptIntent",
                vec![signer_package, content, pubkey_hex, current_user],
            ),
            ForegroundOperation::Nip04Decrypt {
                content,
                pubkey_hex,
                current_user,
            } => (
                "launchNip04DecryptIntent",
                vec![signer_package, content, pubkey_hex, current_user],
            ),
            ForegroundOperation::Nip44Encrypt {
                content,
                pubkey_hex,
                current_user,
            } => (
                "launchNip44EncryptIntent",
                vec![signer_package, content, pubkey_hex, current_user],
            ),
            ForegroundOperation::Nip44Decrypt {
                content,
                pubkey_hex,
                current_user,
            } => (
                "launchNip44DecryptIntent",
                vec![signer_package, content, pubkey_hex, current_user],
            ),
        };
        if RESPONSE_NONCE_SUPPORTED {
            // Trailing argument of the nonce-aware Kotlin overload.
            log::debug!(
                "NIP-55: {} carries {}={}",
                method,
                NONCE_INTENT_EXTRA,
                nonce
            );
            string_args.push(nonce);
        }

        let result = call_static_string_variants(method, &string_args)
            .unwrap_or_else(|| "error:JNI call failed".to_string());

        classify_launch_result(&result)
    }

    /// Launch `operation` for foreground approval under a fresh nonce and
    /// wait for the response that carries that nonce back. Serialized behind a
    /// process-wide async mutex so concurrent NIP-55 requests never collide on
    /// the shared Kotlin activity result slot.
    async fn approve_foreground(
        &self,
        signer_package: &str,
        operation: ForegroundOperation<'_>,
        launch_error: impl FnOnce(String) -> String + Send,
    ) -> Result<String, SignerError> {
        static FOREGROUND_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
            std::sync::OnceLock::new();
        let _guard = FOREGROUND_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;

        let nonce = generate_operation_nonce()?;
        let launched = match Self::launch_foreground_operation(signer_package, &operation, &nonce) {
            Ok(launched) => launched,
            Err(e) => return Err(SignerError::from(launch_error(e))),
        };
        if !launched {
            return Err(SignerError::from(launch_error(
                "another NIP-55 signer approval is already in flight".to_string(),
            )));
        }
        self.wait_for_foreground_operation(operation, &nonce)
            .await
    }

    async fn wait_for_foreground_operation(
        &self,
        operation: ForegroundOperation<'_>,
        nonce: &str,
    ) -> Result<String, SignerError> {
        let start = Instant::now();

        loop {
            match Self::poll_operation_result() {
                OperationIntentPollResult::Ready {
                    result,
                    event,
                    package,
                    rejected,
                    nonce: echoed_nonce,
                } => {
                    // Correlation BEFORE clearing the slot: only clear when the
                    // nonce matches ours (or legacy no-nonce response) so a
                    // response belonging to another operation is never stolen.
                    if let Err(err) = validate_response_nonce(
                        nonce,
                        echoed_nonce.as_deref(),
                        RESPONSE_NONCE_SUPPORTED,
                    ) {
                        log::warn!(
                            "NIP-55: rejecting signer response for invalid/mismatched nonce: {}",
                            err
                        );
                        Self::clear_pending_result();
                        return Err(err);
                    }
                    Self::clear_pending_result();

                    if let Some(package) = package.as_deref()
                        && package != self.signer_package {
                            return Err(SignerError::from(format!(
                                "NIP-55 signer operation returned unexpected package {}",
                                package
                            )));
                        }

                    if rejected {
                        return Err(SignerError::from(
                            "NIP-55 signer request was rejected by the user",
                        ));
                    }

                    return match operation {
                        ForegroundOperation::SignEvent {
                            unsigned,
                            current_user,
                            ..
                        } => {
                            if let Some(event_json) = event {
                                let event = Self::validate_signed_event(
                                    &unsigned,
                                    &event_json,
                                    current_user,
                                )?;
                                serde_json::to_string(&event).map_err(SignerError::backend)
                            } else if let Some(signature) = result {
                                let event = Self::validate_signature_result(unsigned, &signature)?;
                                serde_json::to_string(&event).map_err(SignerError::backend)
                            } else {
                                Err(SignerError::from(
                                    "NIP-55 signer returned no sign_event result",
                                ))
                            }
                        }
                        ForegroundOperation::SignPsbt { .. } => {
                            let signed_psbt = result.ok_or_else(|| {
                                SignerError::from("NIP-55 signer returned no sign_psbt result")
                            })?;
                            validate_signed_psbt(&signed_psbt)
                        }
                        ForegroundOperation::Nip04Encrypt { .. }
                        | ForegroundOperation::Nip04Decrypt { .. }
                        | ForegroundOperation::Nip44Encrypt { .. }
                        | ForegroundOperation::Nip44Decrypt { .. } => result.ok_or_else(|| {
                            SignerError::from(
                                "NIP-55 signer returned no payload for the requested operation",
                            )
                        }),
                    };
                }
                OperationIntentPollResult::InFlight | OperationIntentPollResult::None => {
                    if start.elapsed() >= APPROVAL_TIMEOUT {
                        Self::clear_pending_result();
                        return Err(SignerError::from(
                            "NIP-55 signer operation approval timed out",
                        ));
                    }
                    tokio::time::sleep(APPROVAL_POLL_INTERVAL).await;
                }
                OperationIntentPollResult::Error(err) => {
                    Self::clear_pending_result();
                    return Err(SignerError::from(format!(
                        "NIP-55 signer operation failed: {}",
                        err
                    )));
                }
            }
        }
    }
}

impl AsyncGetPublicKey for Nip55Signer {
    type Error = SignerError;

    fn get_public_key_async(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<PublicKey, SignerError>> + Send + '_>>
    {
        let pk = self.public_key;
        Box::pin(async move { Ok(pk) })
    }

}

impl AsyncSignEvent for Nip55Signer {
    type Error = SignerError;

    fn sign_event_async(
        &self,
        unsigned: UnsignedEvent,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Event, SignerError>> + Send + '_>> {
        let package = self.signer_package.clone();
        let current_user = self.public_key.to_hex();

        Box::pin(async move {
            let event_json = serde_json::to_string(&unsigned).map_err(SignerError::backend)?;
            let kind = unsigned.kind.as_u16();

            if let Some(signed_json) = call_content_resolver(
                "signEventViaContentResolver",
                &[&event_json, &current_user],
                &package,
            )
            .await
            {
                return Self::validate_signed_event(&unsigned, &signed_json, &current_user);
            }

            log::info!(
                "NIP-55: sign_event for kind {} was not pre-approved; requesting exact foreground approval",
                kind
            );

            let operation = ForegroundOperation::SignEvent {
                unsigned: unsigned.clone(),
                event_json: &event_json,
                current_user: &current_user,
            };

            let signed_json = self
                .approve_foreground(
                    &package,
                    operation,
                    |e| format!("{} (kind {}): {}", SIGN_EVENT_REJECTED, kind, e),
                )
                .await?;

            Self::validate_signed_event(&unsigned, &signed_json, &current_user)
        })
    }

}

impl AsyncNip04 for Nip55Signer {
    type Error = SignerError;

    fn nip04_encrypt_async<'a>(
        &'a self,
        public_key: &'a PublicKey,
        content: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, SignerError>> + Send + 'a>> {
        let package = self.signer_package.clone();
        let current_user = self.public_key.to_hex();
        let pubkey_hex = public_key.to_hex();

        Box::pin(async move {
            if let Some(ciphertext) = call_content_resolver(
                "nip04EncryptViaContentResolver",
                &[content, &pubkey_hex, &current_user],
                &package,
            )
            .await
            {
                return Ok(ciphertext);
            }

            let operation = ForegroundOperation::Nip04Encrypt {
                content,
                pubkey_hex: &pubkey_hex,
                current_user: &current_user,
            };

            self.approve_foreground(
                &package,
                operation,
                |e| {
                    format!(
                        "NIP-55 signer rejected nip04_encrypt or not pre-approved: {}",
                        e
                    )
                },
            )
            .await
        })
    }

    fn nip04_decrypt_async<'a>(
        &'a self,
        public_key: &'a PublicKey,
        encrypted_content: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, SignerError>> + Send + 'a>> {
        let package = self.signer_package.clone();
        let current_user = self.public_key.to_hex();
        let pubkey_hex = public_key.to_hex();

        Box::pin(async move {
            if let Some(plaintext) = call_content_resolver(
                "nip04DecryptViaContentResolver",
                &[encrypted_content, &pubkey_hex, &current_user],
                &package,
            )
            .await
            {
                return Ok(plaintext);
            }

            let operation = ForegroundOperation::Nip04Decrypt {
                content: encrypted_content,
                pubkey_hex: &pubkey_hex,
                current_user: &current_user,
            };

            self.approve_foreground(
                &package,
                operation,
                |e| {
                    format!(
                        "NIP-55 signer rejected nip04_decrypt or not pre-approved: {}",
                        e
                    )
                },
            )
            .await
        })
    }

}

impl AsyncNip44 for Nip55Signer {
    type Error = SignerError;

    fn nip44_encrypt_async<'a>(
        &'a self,
        public_key: &'a PublicKey,
        content: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, SignerError>> + Send + 'a>> {
        let package = self.signer_package.clone();
        let current_user = self.public_key.to_hex();
        let pubkey_hex = public_key.to_hex();

        Box::pin(async move {
            if let Some(ciphertext) = call_content_resolver(
                "nip44EncryptViaContentResolver",
                &[content, &pubkey_hex, &current_user],
                &package,
            )
            .await
            {
                return Ok(ciphertext);
            }

            let operation = ForegroundOperation::Nip44Encrypt {
                content,
                pubkey_hex: &pubkey_hex,
                current_user: &current_user,
            };

            self.approve_foreground(
                &package,
                operation,
                |e| {
                    format!(
                        "NIP-55 signer rejected nip44_encrypt or not pre-approved: {}",
                        e
                    )
                },
            )
            .await
        })
    }

    fn nip44_decrypt_async<'a>(
        &'a self,
        public_key: &'a PublicKey,
        payload: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, SignerError>> + Send + 'a>> {
        let package = self.signer_package.clone();
        let current_user = self.public_key.to_hex();
        let pubkey_hex = public_key.to_hex();

        Box::pin(async move {
            if let Some(plaintext) = call_content_resolver(
                "nip44DecryptViaContentResolver",
                &[payload, &pubkey_hex, &current_user],
                &package,
            )
            .await
            {
                return Ok(plaintext);
            }

            let operation = ForegroundOperation::Nip44Decrypt {
                content: payload,
                pubkey_hex: &pubkey_hex,
                current_user: &current_user,
            };

            self.approve_foreground(
                &package,
                operation,
                |e| {
                    format!(
                        "NIP-55 signer rejected nip44_decrypt or not pre-approved: {}",
                        e
                    )
                },
            )
            .await
        })
    }
}

// ---------------------------------------------------------------------------
// JNI bridge helpers
// ---------------------------------------------------------------------------

/// One ContentResolver IPC call, frozen into owned data so it can cross to
/// the blocking thread.
#[derive(Debug, Clone)]
struct IpcRequest {
    method: String,
    /// `signEventViaContentResolver`: `[eventJson, currentUser]`;
    /// `signPsbtContentResolver`: `[psbt, currentUser]`;
    /// `nip04/44Encrypt|DecryptViaContentResolver`:
    /// `[content, pubkey, currentUser]`.
    args: Vec<String>,
    signer_package: String,
}

impl IpcRequest {
    /// `None` for an arity no resolver method has — rejected before any
    /// thread is touched.
    fn new(method: &str, args: &[&str], signer_package: &str) -> Option<Self> {
        if !matches!(args.len(), 2 | 3) {
            return None;
        }
        Some(Self {
            method: method.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            signer_package: signer_package.to_string(),
        })
    }

    /// Java strings after the `Context`, in call order: the signer package,
    /// then the operation arguments.
    fn string_args(&self) -> Vec<&str> {
        std::iter::once(self.signer_package.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect()
    }
}

/// Call a ContentResolver-based static method on MainActivity without
/// blocking the async task's thread.
///
/// For sign_event: args = [eventJson, currentUser]
/// For encrypt/decrypt: args = [content, pubkey, currentUser]
///
/// This is a binder round trip into the signer app's process, which answers
/// as slowly as it pleases — it must not run on the Dioxus UI task that
/// drives the approval UI. The JVM attach happens INSIDE the blocking task:
/// an `AttachGuard` is `!Send` and never crosses a thread boundary.
///
/// `Some(result)` when the operation was pre-approved, `None` when it was
/// not (or the call failed) — the caller then asks the user.
async fn call_content_resolver(
    method: &str,
    args: &[&str],
    signer_package: &str,
) -> Option<String> {
    let Some(request) = IpcRequest::new(method, args, signer_package) else {
        log::error!(
            "NIP-55 JNI: unexpected arg count {} for {}",
            args.len(),
            method
        );
        return None;
    };
    match tokio::task::spawn_blocking(move || call_content_resolver_attached(&request)).await {
        Ok(result) => result,
        Err(e) => {
            log::error!(
                "NIP-55 JNI: blocking task for {} failed: {}",
                method,
                e
            );
            None
        }
    }
}

/// Blocking body of a ContentResolver call: runs on a tokio blocking thread,
/// which [`with_attached_env`] attaches to the JVM for the duration.
fn call_content_resolver_attached(request: &IpcRequest) -> Option<String> {
    call_static_string_variants(&request.method, &request.string_args())
}

/// JNI descriptor of a `static String` method on MainActivity that takes a
/// `Context` followed by `string_arg_count` Java strings.
fn static_string_descriptor(string_arg_count: usize) -> String {
    format!(
        "(Landroid/content/Context;{})Ljava/lang/String;",
        "Ljava/lang/String;".repeat(string_arg_count)
    )
}

/// Attach the calling thread to the JVM for `body` and run it inside a
/// local-reference frame sized for one bridge call.
///
/// `body` receives the env and the application `Context`, and must return
/// only owned data: every local reference dies with the frame. The attach is
/// scoped the same way — the `AttachGuard` is `!Send` and never leaves this
/// function — unless the thread was already attached, in which case it is a
/// no-op.
fn with_attached_env<T>(
    method: &str,
    body: impl for<'a> FnOnce(&mut jni::JNIEnv<'a>, &JObject<'a>) -> Option<T>,
) -> Option<T> {
    crate::android_jni::with_attached_env(|env, context| Ok(body(env, context)))
        .map_err(|e| {
            log::error!("NIP-55 JNI: {}: {}", method, e);
            e
        })
        .ok()
        .flatten()
}

/// Create a Java string per argument. Never logs an argument: they carry
/// DM plaintext and event payloads.
fn new_strings<'a>(
    env: &mut jni::JNIEnv<'a>,
    method: &str,
    args: &[&str],
) -> Option<Vec<JString<'a>>> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        match env.new_string(arg) {
            Ok(s) => out.push(s),
            Err(e) => {
                log::error!(
                    "NIP-55 JNI: new_string for argument {} failed in {}: {}",
                    out.len(),
                    method,
                    e
                );
                clear_pending_exception(env);
                return None;
            }
        }
    }
    Some(out)
}

/// Read a Java `String?` return value: `None` when Java returned null.
fn read_java_string(
    env: &mut jni::JNIEnv<'_>,
    method: &str,
    value: &JObject<'_>,
) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let jstr: &JString = value.into();
    match env.get_string(jstr) {
        Ok(s) => Some(s.to_string_lossy().into_owned()),
        Err(e) => {
            log::error!("NIP-55 JNI: get_string failed in {}: {}", method, e);
            clear_pending_exception(env);
            None
        }
    }
}

/// Call a `static String` method on MainActivity that takes a `Context`
/// followed by `string_args` (in order). `None` for a null return or a
/// failed call.
fn call_static_string_variants(method: &str, string_args: &[&str]) -> Option<String> {
    let descriptor = static_string_descriptor(string_args.len());
    with_attached_env(method, |env, context| {
        let class = find_app_class(env, context, MAIN_ACTIVITY_CLASS)?;
        let j_args = new_strings(env, method, string_args)?;
        let mut jvalues: Vec<JValue> = Vec::with_capacity(1 + j_args.len());
        jvalues.push(JValue::Object(context));
        for arg in &j_args {
            jvalues.push(JValue::Object(arg));
        }
        let result = match env.call_static_method(class, method, descriptor.as_str(), &jvalues) {
            Ok(v) => match v.l() {
                Ok(l) => l,
                Err(e) => {
                    log::error!("NIP-55 JNI: {}.l() failed: {}", method, e);
                    clear_pending_exception(env);
                    return None;
                }
            },
            Err(e) => {
                log::error!("NIP-55 JNI: {} call failed: {}", method, e);
                clear_pending_exception(env);
                return None;
            }
        };
        read_java_string(env, method, &result)
    })
}

/// Call a static method on MainActivity that takes Context and returns String?.
fn call_static_string(method_name: &str) -> Option<String> {
    call_static_string_variants(method_name, &[])
}

/// Call a ContentResolver method that takes (Context, String signerPackage) and returns String?.
fn call_content_resolver_simple(method_name: &str, signer_package: &str) -> Option<String> {
    call_static_string_variants(method_name, &[signer_package])
}

/// Call a static boolean method on MainActivity companion object.
fn call_static_bool(method_name: &str) -> Option<bool> {
    with_attached_env(method_name, |env, context| {
        let class = find_app_class(env, context, MAIN_ACTIVITY_CLASS)?;
        match env.call_static_method(
            class,
            method_name,
            "(Landroid/content/Context;)Z",
            &[JValue::Object(context)],
        ) {
            Ok(v) => match v.z() {
                Ok(b) => Some(b),
                Err(e) => {
                    log::error!("NIP-55 JNI: {}.z() failed: {}", method_name, e);
                    None
                }
            },
            Err(e) => {
                log::error!("NIP-55 JNI: {} call failed: {}", method_name, e);
                clear_pending_exception(env);
                None
            }
        }
    })
}

/// Call a static void method on MainActivity that takes Context.
fn call_static_void(method_name: &str) {
    with_attached_env(method_name, |env, context| {
        let class = find_app_class(env, context, MAIN_ACTIVITY_CLASS)?;
        match env.call_static_method(
            class,
            method_name,
            "(Landroid/content/Context;)V",
            &[JValue::Object(context)],
        ) {
            Ok(_) => {}
            Err(e) => {
                log::error!("NIP-55 JNI: {} call failed: {}", method_name, e);
                clear_pending_exception(env);
            }
        }
        Some(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_nonce_mismatch_is_rejected() {
        for supported in [false, true] {
            let err = validate_response_nonce("abc", Some("abd"), supported)
                .expect_err("a response echoing another request's nonce must be rejected");
            assert!(err.to_string().contains("nonce mismatch"));
            // A malformed (empty) echo is a mismatch too.
            assert!(validate_response_nonce("abc", Some(""), supported).is_err());
        }
    }

    #[test]
    fn response_nonce_missing_is_rejected_only_when_the_responder_echoes() {
        assert!(validate_response_nonce("abc", None, /*supported=*/ true).is_err());
        assert!(validate_response_nonce("abc", None, /*supported=*/ false).is_ok());
    }

    #[test]
    fn response_nonce_match_is_accepted() {
        for supported in [false, true] {
            assert!(validate_response_nonce("abc", Some("abc"), supported).is_ok());
        }
    }

    #[test]
    fn operation_nonce_is_a_fresh_128_bit_lowercase_hex_string() {
        let first = generate_operation_nonce().expect("entropy");
        let second = generate_operation_nonce().expect("entropy");
        assert_eq!(first.len(), OPERATION_NONCE_BYTES * 2);
        assert!(first
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(first, second);
    }

    #[test]
    fn string_descriptors_match_the_kotlin_signatures() {
        // The descriptors the bridge used to hardcode, one per arity.
        assert_eq!(
            static_string_descriptor(0),
            "(Landroid/content/Context;)Ljava/lang/String;"
        );
        assert_eq!(
            static_string_descriptor(1),
            "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"
        );
        assert_eq!(
            static_string_descriptor(2),
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
        );
        assert_eq!(
            static_string_descriptor(3),
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
        );
        assert_eq!(
            static_string_descriptor(4),
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
        );
        // The nonce-aware overloads: one more string.
        assert_eq!(
            static_string_descriptor(5),
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
        );
    }

    #[test]
    fn ipc_request_freezes_the_call_and_orders_its_java_arguments() {
        let request = IpcRequest::new(
            "signEventViaContentResolver",
            &["{event}", "user"],
            "app.signer",
        )
        .expect("2-arity is a resolver method");
        assert_eq!(request.method, "signEventViaContentResolver");
        assert_eq!(
            request.string_args(),
            vec!["app.signer", "{event}", "user"]
        );

        let request = IpcRequest::new(
            "nip44DecryptViaContentResolver",
            &["payload", "pk", "user"],
            "app.signer",
        )
        .expect("3-arity is a resolver method");
        assert_eq!(
            request.string_args(),
            vec!["app.signer", "payload", "pk", "user"]
        );
    }

    #[test]
    fn ipc_request_rejects_arities_no_resolver_method_has() {
        for args in [&[][..], &["a"][..], &["a", "b", "c", "d"][..]] {
            assert!(
                IpcRequest::new("m", args, "pkg").is_none(),
                "arity {} must not reach the JVM",
                args.len()
            );
        }
    }

    #[test]
    fn launch_results_are_classified() {
        assert_eq!(classify_launch_result("launched"), Ok(true));
        assert_eq!(classify_launch_result("already_in_flight"), Ok(false));
        assert!(classify_launch_result("no_instance").is_err());
        assert_eq!(
            classify_launch_result("error:boom"),
            Err("boom".to_string())
        );
        assert!(classify_launch_result("something else")
            .unwrap_err()
            .contains("Unexpected result"));
    }

    #[test]
    fn psbt_encoding_accepts_valid_base64_and_hex() {
        use base64::{
            Engine as _,
            engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
        };

        let sample_raw = b"psbt\xff\x01\x00\x02\x00\x00\x00\x00";
        let sample_b64 = STANDARD.encode(sample_raw);
        let sample_b64_no_pad = STANDARD_NO_PAD.encode(sample_raw);
        let sample_hex = hex::encode(sample_raw);

        assert!(is_valid_psbt_encoding("cHNidP8="));
        assert!(is_valid_psbt_encoding("cHNidP8"));
        assert!(is_valid_psbt_encoding("cHNidP8BAHECAAAA"));
        assert!(is_valid_psbt_encoding(&sample_b64));
        assert!(is_valid_psbt_encoding(&sample_b64_no_pad));
        assert!(is_valid_psbt_encoding("70736274ff"));
        assert!(is_valid_psbt_encoding(&sample_hex));
        assert!(is_valid_psbt_encoding(&sample_hex.to_ascii_uppercase()));
        assert!(is_valid_psbt_encoding("  cHNidP8= \n"));
        assert!(is_valid_psbt_encoding("\t70736274ff00\r\n"));

        let max_hex = format!(
            "70736274ff{}",
            "00".repeat((MAX_PSBT_ENCODED_LEN - PSBT_MAGIC_HEX.len()) / 2)
        );
        assert_eq!(max_hex.len(), MAX_PSBT_ENCODED_LEN);
        assert!(is_valid_psbt_encoding(&max_hex));
    }

    #[test]
    fn psbt_encoding_rejects_empty_oversized_and_garbage() {
        assert!(!is_valid_psbt_encoding(""));
        assert!(!is_valid_psbt_encoding("   \n\t "));
        assert!(!is_valid_psbt_encoding("70736274"));
        assert!(!is_valid_psbt_encoding("70736274fe00"));
        assert!(!is_valid_psbt_encoding("70736274ff0"));
        assert!(!is_valid_psbt_encoding("70736274ffzz"));
        assert!(!is_valid_psbt_encoding("70736274ff 00"));
        assert!(!is_valid_psbt_encoding("cHNidP"));
        // Starts with `cHNidP`, but 5th decoded byte is 0xf0 instead of 0xff.
        assert!(!is_valid_psbt_encoding("cHNidPAA"));
        assert!(!is_valid_psbt_encoding("cHNidP8!@#$"));
        assert!(!is_valid_psbt_encoding("cHNidP8B\nAHECAAAA"));
        assert!(!is_valid_psbt_encoding("not-a-psbt"));
        assert!(!is_valid_psbt_encoding("{}"));
        assert!(!is_valid_psbt_encoding("deadbeef"));

        let oversized_hex = format!(
            "70736274ff{}",
            "00".repeat(MAX_PSBT_ENCODED_LEN / 2)
        );
        assert!(oversized_hex.len() > MAX_PSBT_ENCODED_LEN);
        assert!(!is_valid_psbt_encoding(&oversized_hex));

        let oversized_b64 = format!(
            "cHNidP8B{}",
            "AAAA".repeat(MAX_PSBT_ENCODED_LEN / 4)
        );
        assert!(oversized_b64.len() > MAX_PSBT_ENCODED_LEN);
        assert!(!is_valid_psbt_encoding(&oversized_b64));
    }

    #[test]
    fn validate_signed_psbt_trims_valid_and_rejects_invalid() {
        assert_eq!(
            validate_signed_psbt("  cHNidP8= \n").expect("valid base64 psbt"),
            "cHNidP8="
        );
        assert_eq!(
            validate_signed_psbt("\t70736274ff00 ").expect("valid hex psbt"),
            "70736274ff00"
        );
        assert!(validate_signed_psbt("").is_err());
        assert!(validate_signed_psbt("rejected").is_err());
        assert!(validate_signed_psbt("cHNidPAA").is_err());
    }

    #[test]
    fn ipc_request_supports_sign_psbt_content_resolver() {
        let request = IpcRequest::new(
            "signPsbtContentResolver",
            &["cHNidP8=", "user"],
            "app.signer",
        )
        .expect("2-arity sign_psbt resolver method");
        assert_eq!(request.method, "signPsbtContentResolver");
        assert_eq!(
            request.string_args(),
            vec!["app.signer", "cHNidP8=", "user"]
        );
    }
}
