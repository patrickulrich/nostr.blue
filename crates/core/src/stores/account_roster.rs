//! Per-account multi-account roster with downgrade protection and per-`npub`
//! encrypted credential namespacing.

use nostrblue_protocol::CompactSortExt;
use crate::platform::{secure_storage, storage, timestamp};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

const ROSTER_STORAGE_KEY: &str = "nostr_blue_account_roster_v1";

/// Cached lightweight identity preview `(display_name, picture, nip05)` for
/// roster accounts, enabling frame-0 identity rendering without hitting
/// `localStorage` JSON deserialization on every render and giving `profiles.rs`
/// an O(1) skip check for non-roster pubkeys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RosterProfilePreview {
    pub display_name: Option<String>,
    pub picture: Option<String>,
    pub nip05: Option<String>,
}

#[derive(Default)]
struct RosterPreviewIndex {
    initialized: bool,
    by_pubkey: HashMap<String, RosterProfilePreview>,
}

static ROSTER_PREVIEW_INDEX: LazyLock<RwLock<RosterPreviewIndex>> =
    LazyLock::new(|| RwLock::new(RosterPreviewIndex::default()));

fn populate_index_from_accounts(index: &mut RosterPreviewIndex, accounts: &[RosterAccount]) {
    index.by_pubkey.clear();
    for acct in accounts {
        index.by_pubkey.insert(
            acct.pubkey_hex.to_ascii_lowercase(),
            RosterProfilePreview {
                display_name: acct.display_name.clone(),
                picture: acct.picture.clone(),
                nip05: acct.nip05.clone(),
            },
        );
    }
    index.initialized = true;
}

fn ensure_index_initialized() {
    if ROSTER_PREVIEW_INDEX
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .initialized
    {
        return;
    }
    let accounts = storage::get::<Vec<RosterAccount>>(ROSTER_STORAGE_KEY).unwrap_or_default();
    let mut guard = ROSTER_PREVIEW_INDEX
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if !guard.initialized {
        populate_index_from_accounts(&mut guard, &accounts);
    }
}

/// Instant O(1) cached identity preview for a roster account (used on frame 0
/// before `PROFILE_REGISTRY` finishes loading from DB/relays).
pub fn cached_account_preview(pubkey_hex: &str) -> Option<RosterProfilePreview> {
    ensure_index_initialized();
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    ROSTER_PREVIEW_INDEX
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .by_pubkey
        .get(&pk)
        .cloned()
}

/// Sync freshly loaded Kind-0 profile metadata back into `account_roster` so
/// cold boots and Settings → Saved Accounts always display fresh identity data.
///
/// O(1) fast-path no-op for pubkeys not present in the saved account roster.
pub fn sync_profile_metadata(
    pubkey_hex: &str,
    display_name: Option<String>,
    picture: Option<String>,
    nip05: Option<String>,
) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.len() != 64 {
        return;
    }
    ensure_index_initialized();
    let changed_in_index = {
        let guard = ROSTER_PREVIEW_INDEX
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let Some(existing) = guard.by_pubkey.get(&pk) else {
            return;
        };
        let next_name = display_name.clone().or_else(|| existing.display_name.clone());
        let next_pic = picture.clone().or_else(|| existing.picture.clone());
        let next_nip05 = nip05.clone().or_else(|| existing.nip05.clone());
        existing.display_name != next_name
            || existing.picture != next_pic
            || existing.nip05 != next_nip05
    };
    if !changed_in_index {
        return;
    }
    let mut roster = load_roster();
    let mut updated = false;
    for acct in &mut roster {
        if acct.pubkey_hex.eq_ignore_ascii_case(&pk) {
            if let Some(ref name) = display_name
                && acct.display_name.as_deref() != Some(name.as_str())
            {
                acct.display_name = Some(name.clone());
                updated = true;
            }
            if let Some(ref pic) = picture
                && acct.picture.as_deref() != Some(pic.as_str())
            {
                acct.picture = Some(pic.clone());
                updated = true;
            }
            if let Some(ref nip) = nip05
                && acct.nip05.as_deref() != Some(nip.as_str())
            {
                acct.nip05 = Some(nip.clone());
                updated = true;
            }
        }
    }
    if updated {
        save_roster(&roster);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RosterLoginMethod {
    PrivateKey,
    BrowserExtension,
    RemoteSigner,
    AndroidSigner,
    ReadOnly,
}

impl RosterLoginMethod {
    pub fn is_signing(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PrivateKey => "Private Key",
            Self::BrowserExtension => "NIP-07 Extension",
            Self::RemoteSigner => "NIP-46 Bunker",
            Self::AndroidSigner => "NIP-55 Signer",
            Self::ReadOnly => "Read-Only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterAccount {
    pub pubkey_hex: String,
    pub method: RosterLoginMethod,
    pub display_name: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
    #[serde(default)]
    pub nip05: Option<String>,
    pub bunker_uri: Option<String>,
    pub signer_package: Option<String>,
    pub last_used_at: u64,
}

/// Pure roster mutation enforcing downgrade protection:
/// a signing entry for `pubkey_hex` is NEVER silently downgraded to `ReadOnly`.
pub fn upsert_account_in(accounts: &mut Vec<RosterAccount>, incoming: RosterAccount) {
    if let Some(existing) = accounts
        .iter_mut()
        .find(|a| a.pubkey_hex.eq_ignore_ascii_case(&incoming.pubkey_hex))
    {
        if existing.method.is_signing() && !incoming.method.is_signing() {
            // Downgrade protection: keep the higher-privilege login method.
            existing.last_used_at = incoming.last_used_at;
            if incoming.display_name.is_some() {
                existing.display_name = incoming.display_name;
            }
            if incoming.picture.is_some() {
                existing.picture = incoming.picture;
            }
            if incoming.nip05.is_some() {
                existing.nip05 = incoming.nip05;
            }
            return;
        }
        existing.method = incoming.method;
        if incoming.display_name.is_some() {
            existing.display_name = incoming.display_name;
        }
        if incoming.picture.is_some() {
            existing.picture = incoming.picture;
        }
        if incoming.nip05.is_some() {
            existing.nip05 = incoming.nip05;
        }
        if incoming.bunker_uri.is_some() {
            existing.bunker_uri = incoming.bunker_uri;
        }
        if incoming.signer_package.is_some() {
            existing.signer_package = incoming.signer_package;
        }
        existing.last_used_at = incoming.last_used_at;
    } else {
        accounts.push(incoming);
    }
    accounts.sort_compact_by_key(|a| std::cmp::Reverse(a.last_used_at));
}

pub fn load_roster() -> Vec<RosterAccount> {
    let mut accounts = storage::get::<Vec<RosterAccount>>(ROSTER_STORAGE_KEY).unwrap_or_default();
    accounts.sort_compact_by_key(|a| std::cmp::Reverse(a.last_used_at));
    {
        let mut guard = ROSTER_PREVIEW_INDEX
            .write()
            .unwrap_or_else(|e| e.into_inner());
        populate_index_from_accounts(&mut guard, &accounts);
    }
    accounts
}

fn save_roster(accounts: &[RosterAccount]) {
    let _ = storage::set(ROSTER_STORAGE_KEY, accounts);
    let mut guard = ROSTER_PREVIEW_INDEX
        .write()
        .unwrap_or_else(|e| e.into_inner());
    populate_index_from_accounts(&mut guard, accounts);
}

/// Per-account `secure_storage` key for encrypted NIP-49 `ncryptsec`.
pub fn account_ncryptsec_key(pubkey_hex: &str) -> String {
    format!("account_{pubkey_hex}_ncryptsec")
}

/// Per-account `secure_storage` key for NIP-46 client transport secret key.
pub fn account_app_keys_key(pubkey_hex: &str) -> String {
    format!("account_{pubkey_hex}_app_keys")
}

/// Record/update the active account in the roster and snapshot any available
/// per-account encrypted credentials so switching back later is seamless.
#[cfg_attr(test, allow(dead_code))]
pub fn record_active_account(
    pubkey_hex: &str,
    method: RosterLoginMethod,
    display_name: Option<String>,
    picture: Option<String>,
    nip05: Option<String>,
    bunker_uri: Option<String>,
    signer_package: Option<String>,
) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.len() != 64 {
        return;
    }
    // Mirror active encrypted key material into per-account namespace if present.
    // Skip recording Google-Drive-backup sessions whose ncryptsec uses a
    // one-shot auto-generated password: they cannot be unlocked via the roster
    // password prompt and restore through Google OAuth instead.
    if method == RosterLoginMethod::PrivateKey {
        if storage::get_string("google_backup_user").is_some() {
            return;
        }
        if let Some(ncryptsec) = storage::get_string("nostr_ncryptsec") {
            let _ = secure_storage::set_secret(&account_ncryptsec_key(&pk), &ncryptsec);
        }
    } else if method == RosterLoginMethod::RemoteSigner
        && let Some(app_keys) = secure_storage::get_secret("nostr_app_keys")
    {
        let _ = secure_storage::set_secret(&account_app_keys_key(&pk), &app_keys);
    }

    let mut roster = load_roster();
    upsert_account_in(
        &mut roster,
        RosterAccount {
            pubkey_hex: pk,
            method,
            display_name,
            picture,
            nip05,
            bunker_uri,
            signer_package,
            last_used_at: timestamp::now_secs(),
        },
    );
    save_roster(&roster);
}

/// Remove an account from the roster and wipe its per-account secret entries
/// and persisted local state (credentials, Mostro seed, DM read state, prefs
/// cache, and encrypted Marmot MLS vault blobs).
pub fn remove_account(pubkey_hex: &str) {
    let raw_pk = pubkey_hex.trim();
    let pk = raw_pk.to_ascii_lowercase();
    let mut roster = load_roster();
    roster.retain(|a| !a.pubkey_hex.eq_ignore_ascii_case(&pk));
    save_roster(&roster);
    let _ = secure_storage::delete_secret(&account_ncryptsec_key(&pk));
    let _ = secure_storage::delete_secret(&account_app_keys_key(&pk));
    crate::stores::nwc_store::delete_nwc_uri_for_account(&pk);
    crate::lifecycle::run_account_purge_sync_hooks(&pk);
    let _ = storage::delete(&format!("nb_dm_last_read_v1:{pk}"));
    let _ = storage::delete(&format!("nb_dm_prefs_v1:{pk}"));
    let _ = storage::delete(&format!("nb_dm_unwrap_index_v1:{pk}"));
    let _ = storage::delete(&format!("nb_ots_pending_v1:{pk}"));
    let _ = storage::delete(&format!("nostr.blue/article_progress/{pk}"));
    if !raw_pk.is_empty() && raw_pk != pk {
        let _ = storage::delete(&format!("nostr.blue/article_progress/{raw_pk}"));
    }
    let removing_active = crate::stores::auth_store::mirrored_pubkey()
        .as_deref()
        .is_some_and(|active| active.eq_ignore_ascii_case(&pk));
    if removing_active || roster.is_empty() {
        let _ = storage::delete("nostr_blue_places_location");
        let _ = storage::delete("nostr_blue_places_city");
        let _ = storage::delete("nostr_blue_pow_difficulty");
    }
    let _ = secure_storage::delete_secret(&format!("dm_unwrap_index_key_v1:{pk}"));
    let _ = storage::delete(&format!("marmot_kp_ref_{pk}"));
    let _ = storage::delete(&format!("marmot_kp_slots_{pk}"));
    let _ = storage::delete(&format!("{}{pk}", crate::stores::user_prefs::PREFS_CACHE_PREFIX));
    let _ = storage::delete(&format!(
        "{}{pk}",
        crate::stores::user_prefs::MOSTRO_PREFS_CACHE_PREFIX
    ));
    let _ = storage::delete(&format!("nostr_blue_redeemed_nutzaps_{pk}"));
    let _ = storage::delete(&format!("nostr_blue_unsent_nutzaps_{pk}"));
    let _ = storage::delete(&format!("nostr_blue_scheduled_posts_{pk}"));
    let _ = storage::delete(&format!("nostr_blue_scheduled_tombstones_{pk}"));
    let _ = storage::delete(&format!("scruple_terms_accepted/{pk}"));
    let _ = storage::delete(&format!("bch_terms_accepted/{pk}"));
    let _ = storage::delete(&format!("spark_terms_accepted/{pk}"));
    let state_key = format!("marmot_mls_state_{pk}");
    let msgs_key = format!("marmot_mls_messages_{pk}");
    let purge_pk = pk.clone();
    crate::platform::spawn::spawn_detached(async move {
        let _ = secure_storage::delete_blob(&state_key).await;
        let _ = secure_storage::delete_blob(&msgs_key).await;
        let _ = secure_storage::delete_secret_async(&format!("dm_unwrap_index_key_v1:{purge_pk}")).await;
        crate::stores::nwc_store::delete_nwc_uri_for_account_async(&purge_pk).await;
        crate::lifecycle::run_account_purge_async_hooks(purge_pk).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downgrade_protection_preserves_signing_method_over_readonly() {
        let pk = "a".repeat(64);
        let mut roster = Vec::new();
        upsert_account_in(
            &mut roster,
            RosterAccount {
                pubkey_hex: pk.clone(),
                method: RosterLoginMethod::PrivateKey,
                display_name: Some("Alice".to_string()),
                picture: Some("https://example.com/a.png".to_string()),
                nip05: Some("alice@example.com".to_string()),
                bunker_uri: None,
                signer_package: None,
                last_used_at: 100,
            },
        );
        upsert_account_in(
            &mut roster,
            RosterAccount {
                pubkey_hex: pk.clone(),
                method: RosterLoginMethod::ReadOnly,
                display_name: None,
                picture: None,
                nip05: None,
                bunker_uri: None,
                signer_package: None,
                last_used_at: 200,
            },
        );
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].method, RosterLoginMethod::PrivateKey);
        assert_eq!(roster[0].display_name.as_deref(), Some("Alice"));
        assert_eq!(roster[0].picture.as_deref(), Some("https://example.com/a.png"));
        assert_eq!(roster[0].nip05.as_deref(), Some("alice@example.com"));
        assert_eq!(roster[0].last_used_at, 200);
    }

    #[test]
    fn roster_orders_most_recently_used_first() {
        let mut roster = Vec::new();
        upsert_account_in(
            &mut roster,
            RosterAccount {
                pubkey_hex: "1".repeat(64),
                method: RosterLoginMethod::ReadOnly,
                display_name: None,
                picture: None,
                nip05: None,
                bunker_uri: None,
                signer_package: None,
                last_used_at: 10,
            },
        );
        upsert_account_in(
            &mut roster,
            RosterAccount {
                pubkey_hex: "2".repeat(64),
                method: RosterLoginMethod::RemoteSigner,
                display_name: None,
                picture: None,
                nip05: None,
                bunker_uri: Some("bunker://...".to_string()),
                signer_package: None,
                last_used_at: 50,
            },
        );
        assert_eq!(roster[0].pubkey_hex, "2".repeat(64));
        assert_eq!(roster[1].pubkey_hex, "1".repeat(64));
    }

    #[test]
    fn legacy_roster_json_without_picture_or_nip05_deserializes() {
        let legacy_json = r#"[{
            "pubkey_hex": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "method": "PrivateKey",
            "display_name": "Legacy",
            "bunker_uri": null,
            "signer_package": null,
            "last_used_at": 1700000000
        }]"#;
        let parsed: Vec<RosterAccount> = serde_json::from_str(legacy_json).expect("legacy JSON");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].display_name.as_deref(), Some("Legacy"));
        assert_eq!(parsed[0].picture, None);
        assert_eq!(parsed[0].nip05, None);
    }
}
