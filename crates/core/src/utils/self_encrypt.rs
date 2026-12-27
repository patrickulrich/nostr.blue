//! Async NIP-44 self-encryption helpers via the active main `BlueSigner`,
//! with legacy plaintext JSON fallback for pre-encryption-upgrade NIP-78 blobs.

use serde::de::DeserializeOwned;
use serde::Serialize;

/// Encrypt a JSON string to self using the user's active main signer.
pub async fn encrypt_to_self_signer(json: &str) -> Result<String, String> {
    let signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()?;
    signer
        .nip44_encrypt(&pubkey, json)
        .await
        .map_err(|e| format!("NIP-44 encrypt: {e}"))
}

/// Decrypt content from self using the user's active main signer, with legacy
/// plaintext fallback for pre-encryption-upgrade events.
pub async fn decrypt_from_self_signer<T: DeserializeOwned>(content: &str) -> Result<T, String> {
    let signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()?;
    match signer.nip44_decrypt(&pubkey, content).await {
        Ok(plaintext) => {
            let plaintext = crate::utils::zeroize_string::ZeroizeString(plaintext);
            serde_json::from_str(&plaintext)
                .map_err(|e| format!("decrypted JSON parse: {e}"))
        }
        Err(nip44_err) => match serde_json::from_str::<T>(content) {
            Ok(v) => {
                log::info!(
                    "Falling back to plaintext NIP-78 parse (pre-upgrade event): \
                     NIP-44 error was {nip44_err}"
                );
                Ok(v)
            }
            Err(parse_err) => Err(format!(
                "NIP-44 decrypt failed ({nip44_err}) and plaintext parse failed ({parse_err})"
            )),
        },
    }
}

/// Build a kind 30078 event builder with the given `d`-tag and encrypted content.
pub fn build_event_builder(
    d_tag: &str,
    encrypted_content: String,
) -> nostr::event::EventBuilder {
    nostr::event::EventBuilder::new(nostr::event::Kind::from(30078), encrypted_content)
        .tag(nostr::event::Tag::identifier(d_tag))
}

/// Serialize a payload and encrypt it via the main signer (async track).
pub async fn build_encrypted_signer_event_builder<T: Serialize>(
    d_tag: &str,
    payload: &T,
) -> Result<nostr::event::EventBuilder, String> {
    let json = crate::utils::zeroize_string::ZeroizeString(
        serde_json::to_string(payload).map_err(|e| format!("serialize: {e}"))?,
    );
    let encrypted = encrypt_to_self_signer(&json).await?;
    Ok(build_event_builder(d_tag, encrypted))
}
