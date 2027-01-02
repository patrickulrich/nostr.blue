//! Unified Welcome, App-Wide Terms, BIP-39 Funds Key & Returning-User Discovery State.
//!
//! Core Funding Key & Terms storage/derivation primitives live in
//! `nostrblue_core::stores::onboarding_keys` and are re-exported transparently here.

use std::time::Duration;

use dioxus::prelude::*;
pub use nostrblue_core::stores::onboarding_keys::*;

use crate::stores::{auth_store, nostr_client};
#[cfg(test)]
use nostrblue_protocol::wallet_keys;

/// Step 2 silent discovery: waits boundedly for NIP-65 relays and
/// `UserPrefsBlob` settlement (`MAIN_SLOT`), queries DISCOVERY-only indexers
/// for `0`/`10002`/`10050` (`AGENTS.md` #2), and checks `kind 3`, `kind 17375`,
/// `kind 10022`, and `kind 10063` without ever overwriting unverified remote state (`D7`).
pub async fn discover_returning_user_state() -> OnboardingDiscovery {
    use crate::stores::ui::sidebar_store::Nip78LoadState;

    let mut result = OnboardingDiscovery::default();
    let generation = auth_store::session_generation();
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return result;
    };
    let Ok(pk) = nostr::key::PublicKey::parse(&pubkey_str) else {
        return result;
    };

    // Bounded wait for user's NIP-65 relays to apply before querying their lists
    // (returns immediately once `USER_RELAYS_APPLIED` flips).
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(10),
        "onboarding::discover_returning_user_state",
    )
    .await;
    if !auth_store::session_current(generation) {
        return result;
    }

    // Wait for `UserPrefsBlob` (`kind 30078`, `d = "nostr.blue/prefs"`) to settle
    // so any synced `funds_mnemonic` is restored before deciding whether Step 3
    // should run (returns immediately on settlement; bounded for slow relays or
    // Android NIP-55/NIP-46 decryption prompts).
    crate::stores::user_prefs::migration::wait_for_slot(
        crate::stores::user_prefs::MAIN_SLOT,
        Duration::from_secs(15),
        "onboarding::discover_returning_user_state",
    )
    .await;
    if !auth_store::session_current(generation) {
        return result;
    }

    result.prefs_status = match &*crate::stores::user_prefs::USER_PREFS_STATE.peek() {
        Nip78LoadState::Loaded => DiscoveryStatus::Present,
        Nip78LoadState::LoadedDefaults => DiscoveryStatus::ConfirmedAbsent,
        Nip78LoadState::Pending | Nip78LoadState::Loading | Nip78LoadState::Failed(_) => {
            DiscoveryStatus::FetchFailed
        }
    };

    init_for_active_account();
    crate::stores::dms::load_read_state(&pk.to_hex());
    result.has_funds_key = *FUNDS_KEY_READY.peek() || load_funds_mnemonic().is_some();
    result.marmot_enabled = crate::stores::dms::is_feed_enabled_peek(
        nostrblue_protocol::messaging_types::ChatFeedType::Marmot,
    );
    result.has_local_marmot_vault =
        crate::stores::social::marmot_store::has_local_marmot_vault_sync(&pk.to_hex());
    #[cfg(feature = "mostro")]
    {
        result.has_legacy_mostro_mnemonic =
            crate::routes::mostro_split::has_dedicated_mostro_mnemonic_lightweight();
    }

    // Check kind 0 / 10002 / 10050 / 10063 already hydrated by bootstrap.
    let cached_profile = crate::stores::profiles::get_cached_profile(&pk.to_hex());
    result.has_profile = cached_profile.is_some();
    let mut bch_from_kind0: Option<(nostr::types::Timestamp, String)> = cached_profile
        .as_ref()
        .and_then(|p| p.bch_address.as_deref())
        .and_then(|raw| nostrblue_protocol::bch_tips::normalize_cashaddr(raw).ok())
        .map(|addr| {
            let ts = cached_profile
                .as_ref()
                .and_then(|p| p.event_created_at)
                .map(nostr::types::Timestamp::from_secs)
                .unwrap_or_else(|| nostr::types::Timestamp::from_secs(0));
            (ts, addr)
        });
    result.has_nip65_relays = crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .is_some_and(|m| !m.relays.is_empty());
    result.has_dm_relays = !crate::stores::relay::nip65::get_dm_relays_10050_only().is_empty();
    result.has_blossom_servers = *crate::stores::blossom_store::BLOSSOM_SERVERS_REMOTE_FOUND.peek();

    if result.has_profile {
        result.profile_status = DiscoveryStatus::Present;
    }
    if result.has_nip65_relays {
        result.nip65_relays_status = DiscoveryStatus::Present;
    }
    if result.has_dm_relays {
        result.dm_relays_status = DiscoveryStatus::Present;
    }
    if result.has_blossom_servers {
        result.blossom_servers_status = DiscoveryStatus::Present;
    }

    let Some(client) = nostr_client::get_client() else {
        if !result.has_profile {
            result.profile_status = DiscoveryStatus::FetchFailed;
        }
        if !result.has_nip65_relays {
            result.nip65_relays_status = DiscoveryStatus::FetchFailed;
        }
        if !result.has_dm_relays {
            result.dm_relays_status = DiscoveryStatus::FetchFailed;
        }
        if !result.has_blossom_servers {
            result.blossom_servers_status = DiscoveryStatus::FetchFailed;
        }
        result.contacts_status = DiscoveryStatus::FetchFailed;
        result.marmot_kp_status = DiscoveryStatus::FetchFailed;
        result.funds_key_status = classify_funds_key_status(
            result.has_existing_funds_or_wallet(),
            result.prefs_status,
            false,
            false,
        );
        return result;
    };

    // Query DISCOVERY-only indexers for kind 0 / 10002 / 10050 (plain
    // fetch_events cannot reach DISCOVERY-only indexers).
    let indexer_filter = nostr_sdk::prelude::Filter::new()
        .author(pk)
        .kinds([
            nostr::event::Kind::Metadata,
            nostr::event::Kind::RelayList,
            nostr::event::Kind::InboxRelays,
        ])
        .limit(6);
    let indexer_ok = match crate::stores::relay::nip65::fetch_events_from_indexers(
        &client,
        indexer_filter,
        Duration::from_secs(5),
    )
    .await
    {
        Ok(events) => {
            if !auth_store::session_current(generation) {
                return result;
            }
            if let Some(latest_meta) = events
                .iter()
                .filter(|e| e.kind == nostr::event::Kind::Metadata)
                .max_by_key(|e| e.created_at)
            {
                result.has_profile = true;
                result.profile_status = DiscoveryStatus::Present;
                if let Some(addr) =
                    nostrblue_protocol::bch_tips::parse_kind0_bch_address(&latest_meta.content)
                    && bch_from_kind0
                        .as_ref()
                        .is_none_or(|(ts, _)| latest_meta.created_at >= *ts)
                {
                    bch_from_kind0 = Some((latest_meta.created_at, addr));
                }
            }
            if let Some(rl) = events
                .iter()
                .filter(|e| e.kind == nostr::event::Kind::RelayList)
                .max_by_key(|e| e.created_at)
                && rl.tags.iter().any(|t| t.kind() == "r")
            {
                result.has_nip65_relays = true;
                result.nip65_relays_status = DiscoveryStatus::Present;
            }
            if let Some(dm) = events
                .iter()
                .filter(|e| e.kind == nostr::event::Kind::InboxRelays)
                .max_by_key(|e| e.created_at)
                && dm.tags.iter().any(|t| t.kind() == "relay")
            {
                result.has_dm_relays = true;
                result.dm_relays_status = DiscoveryStatus::Present;
            }
            true
        }
        Err(e) => {
            log::warn!("onboarding discovery: indexer query failed (failing closed): {e}");
            false
        }
    };
    if !auth_store::session_current(generation) {
        return result;
    }

    // Batched query on connected user/default relays for kind 0 / 3 / 10063 / 17375 / 10022 / 10133 / 30443,
    // PLUS a separate filter for kind 30078 BCH legacy d-tags so `#d` never ANDs with the other kinds.
    let blossom_kind = nostr::event::Kind::Custom(
        crate::stores::blossom_store::KIND_USER_BLOSSOM_SERVERS,
    );
    let scruple_tip_config_kind = nostr::event::Kind::Custom(10022);
    let payto_kind = nostr::event::Kind::Custom(crate::utils::nips::nipa3::KIND_PAYMENT_TARGETS);
    let marmot_kp_kind = nostr::event::Kind::Custom(nostrblue_protocol::marmot_types::KIND_KEY_PACKAGE);
    let combined_filter = nostr_sdk::prelude::Filter::new()
        .author(pk)
        .kinds([
            nostr::event::Kind::Metadata,
            nostr::event::Kind::ContactList,
            blossom_kind,
            nostr::event::Kind::CashuWallet,
            scruple_tip_config_kind,
            payto_kind,
            marmot_kp_kind,
        ])
        .limit(32);
    let filter_30078_bch = nostr_sdk::prelude::Filter::new()
        .author(pk)
        .kind(nostr::event::Kind::ApplicationSpecificData)
        .identifiers([
            nostrblue_protocol::bch_tips::LEGACY_BCH_ADDRESS_D_TAG,
            nostrblue_protocol::bch_tips::LEGACY_BCH_WALLET_D_TAG,
        ])
        .limit(4);
    let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.peek();
    let mut bch_from_10133: Option<String> = None;
    let mut bch_from_30078: Option<String> = None;
    let relay_fetch_ok = match nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![combined_filter, filter_30078_bch]),
        nostr_client::FetchProfile::Fast,
    )
    .await
    {
        Ok(events) => {
            if !auth_store::session_current(generation) {
                return result;
            }
            if let Some(latest_meta) = events
                .iter()
                .filter(|e| e.kind == nostr::event::Kind::Metadata)
                .max_by_key(|e| e.created_at)
            {
                result.has_profile = true;
                result.profile_status = DiscoveryStatus::Present;
                if let Some(addr) =
                    nostrblue_protocol::bch_tips::parse_kind0_bch_address(&latest_meta.content)
                    && bch_from_kind0
                        .as_ref()
                        .is_none_or(|(ts, _)| latest_meta.created_at >= *ts)
                {
                    bch_from_kind0 = Some((latest_meta.created_at, addr));
                }
            }
            if let Some(latest_payto) = events
                .iter()
                .filter(|e| e.kind == payto_kind)
                .max_by_key(|e| e.created_at)
            {
                for target in crate::utils::nips::nipa3::parse_payto_targets(latest_payto) {
                    if target.payto_type == "bitcoincash"
                        && let Ok(norm) =
                            nostrblue_protocol::bch_tips::normalize_cashaddr(&target.address)
                    {
                        bch_from_10133 = Some(norm);
                        break;
                    }
                }
            }
            if let Some(latest_bch_30078) = events
                .iter()
                .filter(|e| {
                    e.kind == nostr::event::Kind::ApplicationSpecificData
                        && e.tags.identifier().as_deref()
                            == Some(nostrblue_protocol::bch_tips::LEGACY_BCH_ADDRESS_D_TAG)
                })
                .max_by_key(|e| e.created_at)
            {
                bch_from_30078 =
                    nostrblue_protocol::bch_tips::parse_legacy_30078_bch_address(latest_bch_30078);
            }
            if let Some(latest_legacy_wallet) = events
                .iter()
                .filter(|e| {
                    e.kind == nostr::event::Kind::ApplicationSpecificData
                        && e.pubkey == pk
                        && e.tags.identifier().as_deref()
                            == Some(nostrblue_protocol::bch_tips::LEGACY_BCH_WALLET_D_TAG)
                        && e.verify().is_ok()
                })
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
                && !nostrblue_protocol::bch_tips::is_legacy_wallet_event_tombstoned(
                    latest_legacy_wallet,
                )
            {
                result.has_legacy_bch_wallet_event = true;
            }
            if let Some(latest_contacts) = events
                .iter()
                .filter(|e| e.kind == nostr::event::Kind::ContactList)
                .max_by_key(|e| e.created_at)
            {
                result.follow_count = latest_contacts.tags.public_keys().count();
                if result.follow_count > 0 {
                    result.contacts_status = DiscoveryStatus::Present;
                }
            }
            if let Some(latest_blossom) = events
                .iter()
                .filter(|e| e.kind == blossom_kind)
                .max_by_key(|e| e.created_at)
            {
                let parsed = crate::stores::blossom_store::parse_server_tags(&latest_blossom.tags);
                if !parsed.is_empty() {
                    result.has_blossom_servers = true;
                    result.blossom_servers_status = DiscoveryStatus::Present;
                }
            }
            result.has_cashu_wallet_event = events
                .iter()
                .any(|e| e.kind == nostr::event::Kind::CashuWallet);
            result.has_scruple_tip_config = events
                .iter()
                .any(|e| e.kind == scruple_tip_config_kind);
            // Read-only check for existing published Marmot `kind 30443` KeyPackages
            // (zero signing prompts; inspects `ciphersuite` tag for PQ `0x0020`).
            let kp_events: Vec<&nostr::event::Event> = events
                .iter()
                .filter(|e| e.kind == marmot_kp_kind && !e.content.trim().is_empty())
                .collect();
            if !kp_events.is_empty() {
                result.has_marmot_key_packages = true;
                result.marmot_kp_status = DiscoveryStatus::Present;
                result.marmot_has_pq_kp = kp_events.iter().any(|ev| {
                    ev.tags.iter().any(|t| {
                        let slice = t.as_slice();
                        slice.first().map(String::as_str) == Some("ciphersuite")
                            && slice.get(1).is_some_and(|v| {
                                v.eq_ignore_ascii_case("0x0020") || v.trim() == "32"
                            })
                    })
                });
            }
            true
        }
        Err(e) => {
            log::warn!("onboarding discovery: relay list query failed (failing closed): {e}");
            false
        }
    };

    if let Some(addr) = bch_from_10133
        .or(bch_from_30078)
        .or_else(|| bch_from_kind0.map(|(_, addr)| addr))
    {
        result.has_bch_address = true;
        result.discovered_bch_address = Some(addr);
    }

    // Re-check `UserPrefsBlob` + `FUNDS_KEY_READY` in case NIP-78 decryption
    // settled while the relay list query above was in flight.
    if matches!(result.prefs_status, DiscoveryStatus::FetchFailed | DiscoveryStatus::Unknown) {
        result.prefs_status = match &*crate::stores::user_prefs::USER_PREFS_STATE.peek() {
            Nip78LoadState::Loaded => DiscoveryStatus::Present,
            Nip78LoadState::LoadedDefaults => DiscoveryStatus::ConfirmedAbsent,
            Nip78LoadState::Pending | Nip78LoadState::Loading | Nip78LoadState::Failed(_) => {
                DiscoveryStatus::FetchFailed
            }
        };
    }
    if !result.has_funds_key {
        result.has_funds_key = *FUNDS_KEY_READY.peek() || load_funds_mnemonic().is_some();
    }
    result.funds_key_status = classify_funds_key_status(
        result.has_existing_funds_or_wallet(),
        result.prefs_status,
        relay_fetch_ok,
        user_relays_applied,
    );

    // Only mark lists `ConfirmedAbsent` when authoritative sources answered cleanly.
    if !result.has_nip65_relays {
        result.nip65_relays_status = if indexer_ok {
            DiscoveryStatus::ConfirmedAbsent
        } else {
            DiscoveryStatus::FetchFailed
        };
    }
    if !result.has_dm_relays {
        result.dm_relays_status = if indexer_ok {
            DiscoveryStatus::ConfirmedAbsent
        } else {
            DiscoveryStatus::FetchFailed
        };
    }
    if !result.has_profile {
        result.profile_status = if indexer_ok && relay_fetch_ok {
            DiscoveryStatus::ConfirmedAbsent
        } else {
            DiscoveryStatus::FetchFailed
        };
    }
    if !result.has_blossom_servers {
        result.blossom_servers_status = if relay_fetch_ok && user_relays_applied {
            DiscoveryStatus::ConfirmedAbsent
        } else {
            DiscoveryStatus::FetchFailed
        };
    }
    if result.follow_count == 0 {
        result.contacts_status = if relay_fetch_ok && user_relays_applied {
            DiscoveryStatus::ConfirmedAbsent
        } else {
            DiscoveryStatus::FetchFailed
        };
    }
    if !result.has_marmot_key_packages {
        result.marmot_kp_status = if relay_fetch_ok && user_relays_applied {
            DiscoveryStatus::ConfirmedAbsent
        } else {
            DiscoveryStatus::FetchFailed
        };
    }
    // Refresh `marmot_enabled` after NIP-78 settlement in case prefs landed mid-discovery.
    result.marmot_enabled = crate::stores::dms::is_feed_enabled_peek(
        nostrblue_protocol::messaging_types::ChatFeedType::Marmot,
    );

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn unified_derivation_tree_is_deterministic_and_domain_separated() {
        let seed_a = derive_cashu_nut13_seed(TEST_MNEMONIC).unwrap();
        let seed_b = derive_cashu_nut13_seed(TEST_MNEMONIC).unwrap();
        assert_eq!(seed_a, seed_b);

        let p2pk_a = derive_cashu_p2pk_privkey_hex(TEST_MNEMONIC).unwrap();
        let p2pk_b = derive_cashu_p2pk_privkey_hex(TEST_MNEMONIC).unwrap();
        assert_eq!(p2pk_a, p2pk_b);
        assert_eq!(p2pk_a.len(), 64);

        // Mostro identity key (m/44'/1237'/38383'/0/0) must differ from Cashu P2PK key (m/44'/1237'/17375'/0/0).
        #[cfg(feature = "mostro")]
        let mostro_account = crate::stores::mostro::keys::MOSTRO_ACCOUNT;
        #[cfg(not(feature = "mostro"))]
        let mostro_account: u32 = 38383;
        let mostro_id = wallet_keys::derive_nostr_hd_key(TEST_MNEMONIC, None, mostro_account, 0, 0).unwrap();
        assert_ne!(p2pk_a, mostro_id.secret_key().to_secret_hex());
    }

    #[test]
    fn validate_mnemonic_rejects_bad_checksum_and_length() {
        assert!(validate_funds_mnemonic("not a valid phrase").is_err());
        assert!(validate_funds_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon"
        )
        .is_err());
        assert!(validate_funds_mnemonic(TEST_MNEMONIC).is_ok());
    }

    #[test]
    fn seed_fingerprint_is_8_lowercase_hex_chars() {
        let seed = derive_cashu_nut13_seed(TEST_MNEMONIC).unwrap();
        let fp = seed_fingerprint_8hex(&seed);
        assert_eq!(fp.len(), 8);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(fp, seed_fingerprint_8hex(&seed));
    }

    #[test]
    fn generate_funds_mnemonic_defaults_to_24_words_post_quantum() {
        let generated = generate_funds_mnemonic().unwrap();
        assert!(is_24_word_phrase(&generated));
        assert_eq!(schema_version_for_phrase(&generated), FUNDS_SCHEMA_V3);
        assert!(validate_funds_mnemonic(&generated).is_ok());
        assert_eq!(schema_version_for_phrase(TEST_MNEMONIC), FUNDS_SCHEMA_V2);
    }

    #[test]
    fn conversion_stage_round_trips_json() {
        for stage in [
            ConversionStage::None,
            ConversionStage::Archived,
            ConversionStage::LocalMigrated,
            ConversionStage::NostrUpdated,
            ConversionStage::Completed,
        ] {
            let json = serde_json::to_string(&stage).unwrap();
            let decoded: ConversionStage = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, stage);
        }
    }

    #[test]
    fn funds_key_discovery_fails_closed_when_prefs_or_relays_unverified() {
        let signup = OnboardingDiscovery::for_new_signup();
        assert_eq!(signup.prefs_status, DiscoveryStatus::ConfirmedAbsent);
        assert_eq!(signup.funds_key_status, DiscoveryStatus::ConfirmedAbsent);

        // Unsettled or failed NIP-78 prefs must NEVER report ConfirmedAbsent.
        assert_eq!(
            classify_funds_key_status(false, DiscoveryStatus::FetchFailed, true, true),
            DiscoveryStatus::FetchFailed
        );
        // Relays not applied yet must fail closed even if prefs loaded defaults.
        assert_eq!(
            classify_funds_key_status(false, DiscoveryStatus::ConfirmedAbsent, true, false),
            DiscoveryStatus::FetchFailed
        );
        // Only when both prefs settled cleanly and user relays answered cleanly is it ConfirmedAbsent.
        assert_eq!(
            classify_funds_key_status(false, DiscoveryStatus::Present, true, true),
            DiscoveryStatus::ConfirmedAbsent
        );
        assert_eq!(
            classify_funds_key_status(false, DiscoveryStatus::ConfirmedAbsent, true, true),
            DiscoveryStatus::ConfirmedAbsent
        );
        // Any existing wallet indicator (including Scruple kind 10022) marks Present.
        assert_eq!(
            classify_funds_key_status(true, DiscoveryStatus::FetchFailed, false, false),
            DiscoveryStatus::Present
        );
        let with_scruple = OnboardingDiscovery {
            has_scruple_tip_config: true,
            ..OnboardingDiscovery::default()
        };
        assert!(with_scruple.has_existing_funds_or_wallet());
    }
}
