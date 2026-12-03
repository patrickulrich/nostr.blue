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

use instant::Instant;

use jni::objects::{JClass, JObject, JString, JValue};
use nostr::event::{AsyncSignEvent, Event, Signature, UnsignedEvent};
use nostr::key::{AsyncGetPublicKey, PublicKey};
use nostr::nips::nip04::AsyncNip04;
use nostr::nips::nip44::AsyncNip44;

use super::mobile::clear_pending_exception;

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
const APPROVAL_POLL_INTERVAL: Duration = Duration::from_millis(500);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(45);

/// Class hosting the Kotlin side of the bridge; every JNI call below goes
/// through one of its `@JvmStatic` methods.
const MAIN_ACTIVITY_CLASS: &str = "dev.dioxus.main.MainActivity";

/// Local references one bridge call may create (a class lookup, the
/// context, one string per argument, the returned string). Every call runs
/// inside a frame of this size, so references never pile up on a thread
/// that stays attached to the VM.
const LOCAL_FRAME_CAPACITY: i32 = 16;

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
const RESPONSE_NONCE_SUPPORTED: bool = false;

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

/// Pure: map the Kotlin launcher's status string. `Ok(true)` launched,
/// `Ok(false)` another Intent is already pending, `Err` otherwise.
fn classify_launch_result(result: &str) -> Result<bool, String> {
    match result {
        "launched" => Ok(true),
        "already_in_flight" => Ok(false),
        "no_instance" => Err("No Activity instance available".to_string()),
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

    /// Launch the get_public_key intent for a specific signer package so an
    /// already-connected signer can refresh permissions in place.
    pub fn launch_get_public_key_for_package(signer_package: &str) -> Result<bool, String> {
        let result = call_static_string_with_arg("launchGetPublicKeyForPackage", signer_package)
            .unwrap_or_else(|| "error:JNI call failed".to_string());

        match result.as_str() {
            "launched" => {
                log::info!(
                    "NIP-55: package-scoped get_public_key Intent launched for {}",
                    signer_package
                );
                Ok(true)
            }
            "already_in_flight" => {
                log::info!("NIP-55: Intent already in flight for {}", signer_package);
                Ok(false)
            }
            "no_instance" => {
                log::error!("NIP-55: no Activity instance available");
                Err("No Activity instance available".to_string())
            }
            other if other.starts_with("error:") => {
                let msg = other.strip_prefix("error:").unwrap_or(other);
                log::error!(
                    "NIP-55: launchGetPublicKeyForPackage error for {}: {}",
                    signer_package,
                    msg
                );
                Err(msg.to_string())
            }
            other => {
                log::error!(
                    "NIP-55: unexpected launchGetPublicKeyForPackage result for {}: {}",
                    signer_package,
                    other
                );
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
    /// wait for the response that carries that nonce back. `launch_error`
    /// formats a launch failure for the calling operation.
    async fn approve_foreground(
        &self,
        signer_package: &str,
        operation: ForegroundOperation<'_>,
        launch_error: impl FnOnce(String) -> String + Send,
    ) -> Result<String, SignerError> {
        let nonce = generate_operation_nonce()?;
        Self::launch_foreground_operation(signer_package, &operation, &nonce)
            .map_err(|e| SignerError::from(launch_error(e)))?;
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
                    Self::clear_pending_result();

                    // Correlation first: the result slot is shared by every
                    // operation, so this may be a stale response to an
                    // earlier request.
                    if let Err(err) = validate_response_nonce(
                        nonce,
                        echoed_nonce.as_deref(),
                        RESPONSE_NONCE_SUPPORTED,
                    ) {
                        if echoed_nonce.is_some() {
                            // Another request's response (cleared above):
                            // discard it and keep waiting for ours — under
                            // the same approval deadline.
                            log::warn!(
                                "NIP-55: discarding a signer response to a stale request: {}",
                                err
                            );
                            if start.elapsed() >= APPROVAL_TIMEOUT {
                                return Err(SignerError::from(
                                    "NIP-55 signer operation approval timed out",
                                ));
                            }
                            tokio::time::sleep(APPROVAL_POLL_INTERVAL).await;
                            continue;
                        }
                        return Err(err);
                    }

                    if let Some(package) = package.as_deref() {
                        if package != self.signer_package {
                            return Err(SignerError::from(format!(
                                "NIP-55 signer operation returned unexpected package {}",
                                package
                            )));
                        }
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

/// Find an app class using the app classloader (works from native threads).
///
/// `env.find_class()` uses the system classloader on native threads, which
/// can't see app classes. Instead, we get the app's ClassLoader from the
/// Android context and use `loadClass()`.
fn find_app_class<'a>(
    env: &mut jni::JNIEnv<'a>,
    context: &JObject<'a>,
    class_name: &str,
) -> Option<JClass<'a>> {
    let context_class = match env.get_object_class(context) {
        Ok(c) => c,
        Err(e) => {
            log::error!("NIP-55 JNI: get_object_class failed: {}", e);
            clear_pending_exception(env);
            return None;
        }
    };
    let class_loader = match env.call_method(
        &context_class,
        "getClassLoader",
        "()Ljava/lang/ClassLoader;",
        &[],
    ) {
        Ok(v) => match v.l() {
            Ok(l) => l,
            Err(e) => {
                log::error!("NIP-55 JNI: getClassLoader .l() failed: {}", e);
                clear_pending_exception(env);
                return None;
            }
        },
        Err(e) => {
            log::error!("NIP-55 JNI: getClassLoader call failed: {}", e);
            clear_pending_exception(env);
            return None;
        }
    };
    let _ = env.delete_local_ref(context_class);

    let j_name = match env.new_string(class_name) {
        Ok(s) => s,
        Err(e) => {
            log::error!(
                "NIP-55 JNI: new_string('{}') failed: {}",
                class_name,
                e
            );
            clear_pending_exception(env);
            return None;
        }
    };
    let loaded = match env.call_method(
        &class_loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
        &[JValue::Object(&j_name)],
    ) {
        Ok(v) => match v.l() {
            Ok(l) => l,
            Err(e) => {
                log::error!(
                    "NIP-55 JNI: loadClass .l() failed for '{}': {}",
                    class_name,
                    e
                );
                clear_pending_exception(env);
                return None;
            }
        },
        Err(e) => {
            log::error!(
                "NIP-55 JNI: loadClass('{}') failed: {}",
                class_name,
                e
            );
            clear_pending_exception(env);
            return None;
        }
    };
    // The lookup is done with these two; free them so the frame only ever
    // holds the class this returns.
    let _ = env.delete_local_ref(class_loader);
    let _ = env.delete_local_ref(j_name);

    Some(loaded.into())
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
    let ctx = ndk_context::android_context();
    let vm = match unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) } {
        Ok(v) => v,
        Err(e) => {
            log::error!(
                "NIP-55 JNI: JavaVM::from_raw failed in {}: {}",
                method,
                e
            );
            return None;
        }
    };
    let mut env = match vm.attach_current_thread() {
        Ok(e) => e,
        Err(e) => {
            log::error!(
                "NIP-55 JNI: attach_current_thread failed in {}: {}",
                method,
                e
            );
            return None;
        }
    };

    // SAFETY: the context handle from ndk-context is a global reference
    // that lives for the whole process; it is only read, never deleted.
    let context: JObject<'static> = unsafe { JObject::from_raw(ctx.context().cast()) };

    let outcome: Result<Option<T>, jni::errors::Error> =
        env.with_local_frame(LOCAL_FRAME_CAPACITY, |env| Ok(body(env, &context)));
    outcome.unwrap_or_else(|e| {
        log::error!("NIP-55 JNI: local frame failed in {}: {}", method, e);
        clear_pending_exception(&env);
        None
    })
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

/// Call a static method on MainActivity that takes Context and String and returns String?.
fn call_static_string_with_arg(method_name: &str, arg: &str) -> Option<String> {
    call_static_string_variants(method_name, &[arg])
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
}
