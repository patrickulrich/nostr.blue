//! NIP-51 List Encryption Utilities
//!
//! Handles encrypting/decrypting private list members using NIP-44.
//! Private members are stored as a JSON array in the event content,
//! encrypted to the user's own public key.
//!
//! The array mirrors the event's `tags` array (NIP-51), so every private
//! item is stored and read back verbatim: a `["p", <pubkey>, <relay>,
//! <petname>]` item keeps its relay hint and petname, and items that are not
//! `p` tags survive a decrypt → edit → encrypt round trip. Rebuilding bare
//! `p` tags from the decrypted items used to drop all of that whenever a
//! list was edited.
use crate::stores::nostr_client;
use crate::utils::list_kinds::NAMED_PEOPLE;
use nostr_sdk::prelude::{Event, EventBuilder, Kind, PublicKey, Tag};

/// Serialize private list items to the JSON array stored (NIP-44-encrypted)
/// in a list event's `content`.
///
/// Each tag is written with every element, in order. Pure, and the exact
/// inverse of [`private_tags_from_json`].
fn private_tags_to_json(tags: &[Tag]) -> Result<String, String> {
    let tag_arrays: Vec<Vec<String>> = tags.iter().map(|tag| tag.as_slice().to_vec()).collect();
    serde_json::to_string(&tag_arrays).map_err(|e| format!("Failed to serialize: {}", e))
}

/// Parse the decrypted JSON array back into tags, verbatim.
///
/// An empty `[]` entry names no tag kind and is skipped; anything that is
/// not an array of strings is an error. Pure, and the exact inverse of
/// [`private_tags_to_json`].
fn private_tags_from_json(json: &str) -> Result<Vec<Tag>, String> {
    let tag_arrays: Vec<Vec<String>> =
        serde_json::from_str(json).map_err(|e| format!("Invalid private tags format: {}", e))?;
    tag_arrays
        .into_iter()
        .filter(|arr| !arr.is_empty())
        .map(|arr| Tag::parse(arr).map_err(|e| format!("Invalid private tag: {}", e)))
        .collect()
}

/// Whether `tag` is a `p` tag naming `pubkey`, by any encoding (hex or
/// bech32) and whatever else the tag carries.
fn tag_names_pubkey(tag: &Tag, pubkey: &PublicKey) -> bool {
    tag.kind() == "p"
        && tag
            .content()
            .and_then(|content| PublicKey::parse(content).ok())
            .is_some_and(|named| named == *pubkey)
}
/// Decrypt private tags from a list event's content
///
/// Private tags are stored as a NIP-44 (or legacy NIP-04) encrypted JSON array in the event content.
/// The array format mirrors the event `tags` array: `[["p", "pubkey1"], ["p", "pubkey2", "relay", "petname"], ["e", "..."], ...]`
///
/// The tags are returned exactly as stored — every element of every item.
pub async fn decrypt_private_tags(event: &Event) -> Result<Vec<Tag>, String> {
    if event.content.is_empty() {
        return Ok(Vec::new());
    }
    // NIP-51 private tags are encrypted to self by the list author. Refusing
    // other authors' events prevents cross-user private-tag injection and
    // unsolicited NIP-07/46/55 signer decrypt prompts when viewing others' lists.
    let our_pubkey = nostr_client::get_cached_pubkey()?;
    if event.pubkey != our_pubkey {
        return Ok(Vec::new());
    }
    let signer = crate::stores::signer::get_signer()
        .ok_or("Client not initialized")?
        .as_nostr_signer();
    // Legacy NIP-51 private lists encrypted with NIP-04 carry `?iv=`;
    // modern lists use NIP-44. Never fall back to NIP-04 when `?iv=` is absent
    // (avoids unnecessary legacy decrypt prompts and downgrade behavior).
    let is_legacy_nip04 = event.content.contains("?iv=");
    let decrypted = if is_legacy_nip04 {
        signer
            .nip04_decrypt(&event.pubkey, &event.content)
            .await
            .map_err(|e04| format!("Failed to decrypt legacy NIP-04 list: {e04}"))?
    } else {
        signer
            .nip44_decrypt(&event.pubkey, &event.content)
            .await
            .map_err(|e44| format!("Failed to decrypt NIP-44 list: {e44}"))?
    };
    if decrypted.is_empty() || decrypted == "[]" {
        return Ok(Vec::new());
    }
    private_tags_from_json(&decrypted)
}
/// Encrypt tags for private storage in event content
///
/// Tags are serialized to JSON array format and encrypted using NIP-44.
pub async fn encrypt_private_tags(tags: &[Tag]) -> Result<String, String> {
    let pubkey = nostr_client::get_cached_pubkey()?;
    encrypt_private_tags_for_pubkey(tags, pubkey).await
}

/// Encrypt tags for private storage in event content, verifying that the active
/// signer matches `expected_pubkey` so a concurrent account switch can never
/// encrypt Account A's private list items under Account B's key.
pub async fn encrypt_private_tags_for_pubkey(
    tags: &[Tag],
    expected_pubkey: PublicKey,
) -> Result<String, String> {
    if tags.is_empty() {
        return Ok(String::new());
    }
    let signer = crate::stores::signer::get_signer()
        .ok_or("Client not initialized")?
        .as_nostr_signer();
    let signer_pk = signer
        .get_public_key()
        .await
        .map_err(|e| format!("Failed to verify signer public key: {}", e))?;
    if signer_pk != expected_pubkey {
        return Err("Active signer does not match the list owner's pubkey".to_string());
    }
    let json = private_tags_to_json(tags)?;
    signer
        .nip44_encrypt(&expected_pubkey, &json)
        .await
        .map_err(|e| format!("Failed to encrypt: {}", e))
}
/// Add a person to a list, optionally as a private (encrypted) member
///
/// Returns the new event after publishing to relays.
pub async fn add_person_to_list(
    list_event: &Event,
    person_pubkey: &str,
    is_private: bool,
) -> Result<(), String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    let target_pubkey =
        PublicKey::parse(person_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let mut public_tags: Vec<Tag> =
        crate::utils::nips::nip89::strip_client_tags(list_event.tags.clone().into_iter().collect());
    let mut private_tags = decrypt_private_tags(list_event).await.map_err(|e| {
        log::error!("Failed to decrypt private tags: {}", e);
        format!(
            "Cannot modify list: failed to decrypt private members ({})",
            e
        )
    })?;
    let already_public = public_tags.iter().any(|tag| tag_names_pubkey(tag, &target_pubkey));
    let already_private = private_tags.iter().any(|tag| tag_names_pubkey(tag, &target_pubkey));
    if already_public || already_private {
        return Err("Person is already in this list".to_string());
    }
    let new_tag = Tag::public_key(target_pubkey);
    if is_private {
        // The other private items are re-encrypted as they were decrypted:
        // relay hints, petnames and non-`p` items included.
        private_tags.push(new_tag);
    } else {
        public_tags.push(new_tag);
    }
    let encrypted_content = encrypt_private_tags(&private_tags).await?;
    let builder = EventBuilder::new(list_event.kind, encrypted_content).tags(public_tags);
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("list".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    Ok(())
}
/// Remove a person from a list (checks both public and private members)
#[allow(dead_code)]
pub async fn remove_person_from_list(
    list_event: &Event,
    person_pubkey: &str,
) -> Result<(), String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    let target_pubkey =
        PublicKey::parse(person_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let public_tags: Vec<Tag> =
        crate::utils::nips::nip89::strip_client_tags(list_event.tags.clone().into_iter().collect())
            .into_iter()
            .filter(|tag| !tag_names_pubkey(tag, &target_pubkey))
            .collect();
    // Only the tags naming this person go; every other private item is
    // re-encrypted exactly as it was stored.
    let private_tags: Vec<Tag> = decrypt_private_tags(list_event)
        .await
        .map_err(|e| {
            log::error!("Failed to decrypt private tags: {}", e);
            format!(
                "Cannot modify list: failed to decrypt private members ({})",
                e
            )
        })?
        .into_iter()
        .filter(|tag| !tag_names_pubkey(tag, &target_pubkey))
        .collect();
    let encrypted_content = encrypt_private_tags(&private_tags).await?;
    let builder = EventBuilder::new(list_event.kind, encrypted_content).tags(public_tags);
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("list".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    Ok(())
}
/// Result of getting list members with decryption status
pub struct ListMembersResult {
    pub members: Vec<PublicKey>,
    /// Whether private member decryption succeeded (false if decryption failed)
    pub private_decryption_succeeded: bool,
}
/// Get all members of a list (public + decrypted private)
///
/// This is the main function used when loading a feed from a people list.
pub async fn get_all_list_members(list_event: &Event) -> Result<Vec<PublicKey>, String> {
    let result = get_all_list_members_with_status(list_event).await?;
    Ok(result.members)
}
/// Get all members with indication of whether private decryption succeeded
///
/// Use this when you need to know if the member count is accurate or partial.
/// If `private_decryption_succeeded` is false, the returned members are only
/// the public ones (private members could not be decrypted).
pub async fn get_all_list_members_with_status(
    list_event: &Event,
) -> Result<ListMembersResult, String> {
    let mut members = Vec::new();
    for tag in list_event.tags.iter() {
        if tag.kind() == "p"
            && let Some(pk_str) = tag.content()
                && let Ok(pk) = PublicKey::parse(pk_str) {
                    members.push(pk);
                }
    }
    let (private_tags, decryption_succeeded) = match decrypt_private_tags(list_event).await {
        Ok(tags) => (tags, true),
        Err(e) => {
            log::warn!(
                "Failed to decrypt private members, showing public only: {}",
                e
            );
            (Vec::new(), false)
        }
    };
    for tag in private_tags {
        if tag.kind() == "p"
            && let Some(pk_str) = tag.content()
                && let Ok(pk) = PublicKey::parse(pk_str)
                    && !members.contains(&pk) {
                        members.push(pk);
                    }
    }
    Ok(ListMembersResult {
        members,
        private_decryption_succeeded: decryption_succeeded,
    })
}
/// Create a new people list with optional initial members
///
/// If `is_private_default` is true, an empty encrypted content field is created
/// to establish the pattern for future private members.
///
/// Returns the created Event on success.
pub async fn create_people_list(
    name: String,
    description: Option<String>,
    is_private_default: bool,
) -> Result<Event, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let name = name.trim();
    if name.is_empty() {
        return Err("List name cannot be empty".to_string());
    }
    if name.len() > 100 {
        return Err("List name too long (max 100 characters)".to_string());
    }
    let unique_id = uuid::Uuid::new_v4().to_string();
    let mut tags = vec![
        Tag::identifier(&unique_id),
        Tag::custom(
            "name",
            vec![name.to_string()],
        ),
        Tag::custom(
            "alt",
            vec!["List of people".to_string()],
        ),
    ];
    if let Some(desc) = description {
        let desc = desc.trim();
        if !desc.is_empty() {
            tags.push(Tag::custom(
                "description",
                vec![desc.to_string()],
            ));
        }
    }
    let content = if is_private_default {
        let pubkey = crate::stores::nostr_client::get_cached_pubkey()
            .map_err(|e| format!("Failed to get pubkey: {}", e))?;
        signer
            .nip44_encrypt(&pubkey, "[]")
            .await
            .map_err(|e| format!("Failed to encrypt: {}", e))?
    } else {
        String::new()
    };
    let builder = EventBuilder::new(Kind::from(NAMED_PEOPLE), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("list".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign list event: {}", e))?;
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::EventId;
    use nostr::key::Keys;
    use nostr::nips::nip19::ToBech32;
    use nostr::nips::nip44::{self, Version};

    const PK: &str = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";

    fn tag(parts: &[&str]) -> Tag {
        Tag::parse(parts.iter().copied()).unwrap()
    }

    fn slices(tags: &[Tag]) -> Vec<Vec<String>> {
        tags.iter().map(|t| t.as_slice().to_vec()).collect()
    }

    /// A private list holding more than bare pubkeys: a follow with a relay
    /// hint and petname, a thread reference, and a hashtag.
    fn rich_private_items() -> Vec<Tag> {
        let event_id = EventId::from_slice(&[7u8; 32]).unwrap().to_hex();
        vec![
            tag(&["p", PK, "wss://relay.example", "alice"]),
            tag(&["e", &event_id, "wss://relay.example", "mention"]),
            tag(&["t", "nostr"]),
            tag(&["p", PK]),
        ]
    }

    #[test]
    fn private_items_round_trip_verbatim() {
        let items = rich_private_items();
        let event_id = EventId::from_slice(&[7u8; 32]).unwrap().to_hex();
        let json = private_tags_to_json(&items).expect("serialize");
        // Stored exactly as the event's tags would be, one array per item.
        assert_eq!(
            json,
            format!(
                r#"[["p","{PK}","wss://relay.example","alice"],["e","{event_id}","wss://relay.example","mention"],["t","nostr"],["p","{PK}"]]"#
            )
        );
        let back = private_tags_from_json(&json).expect("parse");
        assert_eq!(slices(&back), slices(&items));
    }

    #[test]
    fn nip44_round_trip_keeps_every_private_item() {
        // The exact pipeline of `encrypt_private_tags` → `decrypt_private_tags`
        // (serialize, NIP-44 encrypt to self, decrypt, parse), minus the signer.
        let items = rich_private_items();
        let json = private_tags_to_json(&items).unwrap();
        let keys = Keys::generate();
        let encrypted =
            nip44::encrypt(keys.secret_key(), &keys.public_key(), json.as_bytes(), Version::V2)
                .expect("encrypt");
        let decrypted = nip44::decrypt(keys.secret_key(), &keys.public_key(), &encrypted)
            .expect("decrypt");
        let back = private_tags_from_json(&decrypted).unwrap();
        assert_eq!(slices(&back), slices(&items));
    }

    #[test]
    fn removing_one_person_keeps_the_other_items_intact() {
        let items = rich_private_items();
        let person = PublicKey::parse(PK).unwrap();
        let other = PublicKey::from_slice(&[9u8; 32]).unwrap();

        // Somebody else: nothing is touched.
        let kept: Vec<Tag> = items
            .iter()
            .filter(|t| !tag_names_pubkey(t, &other))
            .cloned()
            .collect();
        assert_eq!(slices(&kept), slices(&items));

        // This person: both of their tags go — petname included — and only those.
        let kept: Vec<Tag> = items
            .iter()
            .filter(|t| !tag_names_pubkey(t, &person))
            .cloned()
            .collect();
        assert_eq!(slices(&kept), slices(&items[1..3]));
    }

    #[test]
    fn tag_names_pubkey_matches_any_encoding_and_extra_elements() {
        let person = PublicKey::parse(PK).unwrap();
        assert!(tag_names_pubkey(&tag(&["p", PK]), &person));
        assert!(tag_names_pubkey(&tag(&["p", PK, "wss://relay.example", "alice"]), &person));
        assert!(tag_names_pubkey(
            &tag(&["p", &person.to_bech32().unwrap(), "bob"]),
            &person
        ));
        assert!(!tag_names_pubkey(&tag(&["e", PK]), &person));
        assert!(!tag_names_pubkey(&tag(&["p", "not-a-pubkey"]), &person));
        assert!(!tag_names_pubkey(&tag(&["p", ""]), &person));
    }

    #[test]
    fn from_json_skips_empty_items_and_rejects_malformed_input() {
        let back = private_tags_from_json(&format!(r#"[[], ["p", "{PK}"], []]"#)).unwrap();
        assert_eq!(slices(&back), vec![vec!["p".to_string(), PK.to_string()]]);

        assert!(private_tags_from_json("not json").is_err());
        assert!(private_tags_from_json(r#"{"p": "x"}"#).is_err());
        assert!(private_tags_from_json(r#"[["p", 1]]"#).is_err());
    }
}
