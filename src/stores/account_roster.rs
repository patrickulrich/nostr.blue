//! Per-account multi-account roster with downgrade protection and per-`npub`
//! encrypted credential namespacing.

use crate::platform::{secure_storage, storage, timestamp};
use serde::{Deserialize, Serialize};

const ROSTER_STORAGE_KEY: &str = "nostr_blue_account_roster_v1";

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
            return;
        }
        existing.method = incoming.method;
        if incoming.display_name.is_some() {
            existing.display_name = incoming.display_name;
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
    accounts.sort_by_key(|a| std::cmp::Reverse(a.last_used_at));
}

pub fn load_roster() -> Vec<RosterAccount> {
    let mut accounts = storage::get::<Vec<RosterAccount>>(ROSTER_STORAGE_KEY).unwrap_or_default();
    accounts.sort_by_key(|a| std::cmp::Reverse(a.last_used_at));
    accounts
}

fn save_roster(accounts: &[RosterAccount]) {
    let _ = storage::set(ROSTER_STORAGE_KEY, accounts);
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
    bunker_uri: Option<String>,
    signer_package: Option<String>,
) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.len() != 64 {
        return;
    }
    // Mirror active encrypted key material into per-account namespace if present.
    // Skip mirroring Google-Drive-backup sessions whose ncryptsec uses an
    // un-unlockable generated password (they restore via Google OAuth instead).
    if method == RosterLoginMethod::PrivateKey
        && storage::get_string("google_backup_user").is_none()
    {
        if let Some(ncryptsec) = storage::get_string("nostr_ncryptsec") {
            let _ = secure_storage::set_secret(&account_ncryptsec_key(&pk), &ncryptsec);
        }
    } else if method == RosterLoginMethod::RemoteSigner
        && let Some(app_keys) = secure_storage::get_secret("nostr_app_keys") {
            let _ = secure_storage::set_secret(&account_app_keys_key(&pk), &app_keys);
        }

    let mut roster = load_roster();
    upsert_account_in(
        &mut roster,
        RosterAccount {
            pubkey_hex: pk,
            method,
            display_name,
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
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    let mut roster = load_roster();
    roster.retain(|a| !a.pubkey_hex.eq_ignore_ascii_case(&pk));
    save_roster(&roster);
    let _ = secure_storage::delete_secret(&account_ncryptsec_key(&pk));
    let _ = secure_storage::delete_secret(&account_app_keys_key(&pk));
    #[cfg(feature = "mostro")]
    crate::stores::mostro::keys::purge_account_storage(&pk);
    crate::stores::onboarding::purge_account_funds_storage(&pk);
    let _ = storage::delete(&format!("nb_dm_last_read_v1:{pk}"));
    let _ = storage::delete(&format!("marmot_kp_ref_{pk}"));
    let _ = storage::delete(&format!("{}{pk}", crate::stores::user_prefs::PREFS_CACHE_PREFIX));
    let _ = storage::delete(&format!(
        "{}{pk}",
        crate::stores::user_prefs::MOSTRO_PREFS_CACHE_PREFIX
    ));
    let _ = storage::delete(&format!("nostr_blue_redeemed_nutzaps_{pk}"));
    let _ = storage::delete(&format!("nostr_blue_unsent_nutzaps_{pk}"));
    let state_key = format!("marmot_mls_state_{pk}");
    let msgs_key = format!("marmot_mls_messages_{pk}");
    crate::platform::spawn::spawn_detached(async move {
        let _ = secure_storage::delete_blob(&state_key).await;
        let _ = secure_storage::delete_blob(&msgs_key).await;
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
                bunker_uri: None,
                signer_package: None,
                last_used_at: 200,
            },
        );
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].method, RosterLoginMethod::PrivateKey);
        assert_eq!(roster[0].display_name.as_deref(), Some("Alice"));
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
                bunker_uri: Some("bunker://...".to_string()),
                signer_package: None,
                last_used_at: 50,
            },
        );
        assert_eq!(roster[0].pubkey_hex, "2".repeat(64));
        assert_eq!(roster[1].pubkey_hex, "1".repeat(64));
    }
}
