//! Encrypt/decrypt helpers for the unified preference blobs.
//!
//! Main-signer async helpers live in `nostrblue_core::utils::self_encrypt`;
//! Mostro sync helpers remain here until `crates/mostro-ui` extracts.

#[allow(unused_imports)]
pub use nostrblue_core::utils::self_encrypt::{
    build_encrypted_signer_event_builder, build_event_builder, decrypt_from_self_signer,
    encrypt_to_self_signer,
};
#[cfg(feature = "mostro")]
use serde::{de::DeserializeOwned, Serialize};

/// Encrypt a JSON string to self using the Mostro identity key (sync).
/// Delegates to `private_app_data::encrypt_to_self`.
#[cfg(feature = "mostro")]
pub fn encrypt_to_self_mostro(json: &str) -> Result<String, String> {
    crate::stores::private_app_data::encrypt_to_self(json)
}

/// Decrypt content from self using the Mostro identity key, with legacy
/// plaintext fallback. Delegates to `private_app_data::decrypt_from_self_or_legacy`.
#[cfg(feature = "mostro")]
pub fn decrypt_from_self_mostro<T: DeserializeOwned>(content: &str) -> Result<T, String> {
    crate::stores::private_app_data::decrypt_from_self_or_legacy(content)
}

/// Serialize a payload, encrypt it, and return the event builder.
/// Uses the Mostro identity key (sync track).
#[cfg(feature = "mostro")]
pub fn build_encrypted_mostro_event_builder<T: Serialize>(
    d_tag: &str,
    payload: &T,
) -> Result<nostr::event::EventBuilder, String> {
    let json = crate::utils::zeroize_string::ZeroizeString(
        serde_json::to_string(payload).map_err(|e| format!("serialize: {e}"))?,
    );
    let encrypted = encrypt_to_self_mostro(&json)?;
    Ok(build_event_builder(d_tag, encrypted))
}
