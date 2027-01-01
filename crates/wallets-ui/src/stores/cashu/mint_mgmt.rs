//! Mint management
//!
//! Functions for adding, removing, and managing mints.
//! Includes counter backup/restore for mint re-addition.
use super::engine_client;
use super::errors::CashuResult;
use super::internal::{
    build_preserved_non_unspent_tokens, get_non_spent_proofs_for_mint, inject_proofs_to_engine,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::proofs::proof_data_to_dto;
use super::signals::{
    try_acquire_mint_lock, InFlightGuard, COUNTER_BACKUPS, PENDING_NOSTR_EVENTS, WALLET_STATE,
    WALLET_TOKENS,
};
use super::types::{
    ConsolidationResult, CounterBackup, DiscoveredMint, InFlightSendRequest, MintInfoDisplay,
    MintRecommendation, OperationType, ProofData, ProofState, TokenData, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::platform::timestamp::now_secs;
use crate::stores::{cashu_cdk_bridge, nostr_client};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind};
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_amount, is_auth_unit, normalize_cashu_unit,
    CashuCurrencyUnit, CashuProofDto, CashuProofState, CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;
use std::sync::OnceLock;

const BATCH_PROOF_SIZE: usize = 100;
static WALLET_SNAPSHOT_PUBLISH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn wallet_snapshot_publish_lock() -> &'static tokio::sync::Mutex<()> {
    WALLET_SNAPSHOT_PUBLISH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn publish_wallet_snapshot(privkey: &str, mints: &[String]) -> Result<Event, String> {
    let seed_hex: Option<zeroize::Zeroizing<String>> =
        match super::internal::derive_wallet_seed().await {
            Ok(mut seed) => {
                let encoded = zeroize::Zeroizing::new(hex::encode(seed));
                zeroize::Zeroize::zeroize(&mut seed);
                Some(encoded)
            }
            Err(e) => {
                log::warn!(
                    "Could not read active wallet seed while updating kind-17375 snapshot: {}",
                    e
                );
                None
            }
        };
    let (event, _mint_urls) = super::init::build_wallet_snapshot_event(
        privkey,
        seed_hex.as_deref().map(String::as_str),
        mints,
    )
    .await?;
    Ok(event)
}

async fn publish_or_queue_wallet_snapshot(event: Event) -> Result<(), String> {
    let metadata = HashMap::new();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        metadata,
    )
    .await;
    Ok(())
}

async fn queue_mint_deletion_event_durably(
    builder: nostr::event::EventBuilder,
) -> Result<(), String> {
    super::events::enqueue_cashu_event(builder, None, None).await
}

#[derive(Debug, Clone)]
pub struct KeysetCollision {
    pub keyset_id: String,
    pub existing_mint: String,
}

/// Check if a new mint has any keysets that collide with existing mints.
pub async fn check_keyset_collision(new_mint_url: &str) -> Result<Vec<KeysetCollision>, String> {
    log::debug!("Checking for keyset collisions with {}", new_mint_url);
    let mut extra_known_keysets: HashMap<String, String> = HashMap::new();
    {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        for token in tokens.iter() {
            for proof in &token.proofs {
                if let Some(keyset_id) = extract_keyset_id_from_proof(proof) {
                    extra_known_keysets
                        .entry(keyset_id)
                        .or_insert_with(|| token.mint.clone());
                }
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    let collisions = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::CheckKeysetCollisions {
            new_mint_url: normalize_mint_url(new_mint_url),
            extra_known_keysets,
            proxy_url,
        },
    )
    .await?
    {
        CashuWorkerResponse::KeysetCollisions { collisions } => collisions,
        other => {
            return Err(format!(
                "Unexpected response checking keyset collisions: {other:?}"
            ));
        }
    };
    let result: Vec<KeysetCollision> = collisions
        .into_iter()
        .map(|(keyset_id, existing_mint)| {
            log::warn!(
                "Keyset collision detected! Keyset {} exists on both {} and {}",
                keyset_id,
                existing_mint,
                new_mint_url
            );
            KeysetCollision {
                keyset_id,
                existing_mint,
            }
        })
        .collect();
    if result.is_empty() {
        log::debug!("No keyset collisions found for {}", new_mint_url);
    }
    Ok(result)
}

const KEYSET_ID_STRLEN_V1: usize = 16;
const KEYSET_ID_STRLEN_V2: usize = 66;

fn is_valid_keyset_id(id: &str) -> bool {
    (id.len() == KEYSET_ID_STRLEN_V1 || id.len() == KEYSET_ID_STRLEN_V2)
        && !id.contains('_')
        && id.chars().all(|c| c.is_ascii_hexdigit())
}

fn extract_keyset_id_from_proof(proof: &ProofData) -> Option<String> {
    if is_valid_keyset_id(&proof.id) {
        return Some(proof.id.clone());
    }
    None
}

pub fn get_mints() -> Vec<String> {
    WALLET_STATE
        .read()
        .as_ref()
        .map(|w| w.mints.clone())
        .unwrap_or_default()
}

pub fn get_mint_spendable_balance(mint_url: &str) -> u64 {
    get_mint_unit_spendable_balance(mint_url, "sat")
}

pub fn get_mint_unit_spendable_balance(mint_url: &str, unit: &str) -> u64 {
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return 0;
    }
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt))
}

/// Spendable balances grouped by normalized unit for a single mint, excluding
/// NUT-22 `"auth"` and sorted by [`cashu_unit_sort_key`].
pub fn get_mint_balances_by_unit(mint_url: &str) -> Vec<(String, u64)> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut totals: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for token in tokens.iter().filter(|t| mint_matches(&t.mint, mint_url)) {
        let unit = normalize_cashu_unit(&token.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        let sum = token
            .proofs
            .iter()
            .filter(|p| p.state == ProofState::Unspent)
            .map(|p| p.amount)
            .fold(0u64, u64::saturating_add);
        if sum > 0 {
            let entry = totals.entry(unit).or_insert(0);
            *entry = entry.saturating_add(sum);
        }
    }
    let mut list: Vec<(String, u64)> = totals.into_iter().collect();
    list.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    list
}

/// Number of unspent proofs for a specific `(mint_url, unit)`.
pub fn get_mint_unit_proof_count(mint_url: &str, unit: &str) -> usize {
    let norm_unit = normalize_cashu_unit(unit);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .count()
}

/// Unspent proof counts grouped by normalized unit for a single mint.
pub fn get_mint_proof_counts_by_unit(mint_url: &str) -> Vec<(String, usize)> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for token in tokens.iter().filter(|t| mint_matches(&t.mint, mint_url)) {
        let unit = normalize_cashu_unit(&token.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        let n = token
            .proofs
            .iter()
            .filter(|p| p.state == ProofState::Unspent)
            .count();
        if n > 0 {
            *counts.entry(unit).or_insert(0) += n;
        }
    }
    let mut list: Vec<(String, usize)> = counts.into_iter().collect();
    list.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    list
}

/// All spendable units known for a mint (union of held token units and cached
/// `MINT_CAPABILITIES.supported_units`), excluding `"auth"` and sorted by
/// [`cashu_unit_sort_key`]. Always returns at least `["sat"]`.
pub fn get_mint_available_units(mint_url: &str) -> Vec<String> {
    let mut set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        for token in tokens.iter().filter(|t| mint_matches(&t.mint, mint_url)) {
            let u = normalize_cashu_unit(&token.unit);
            if !is_auth_unit(&u) {
                set.insert(u);
            }
        }
    }
    if let Some(caps) = super::signals::get_mint_capabilities(mint_url) {
        for u in caps.supported_units {
            let norm = normalize_cashu_unit(&u);
            if !is_auth_unit(&norm) {
                set.insert(norm);
            }
        }
    }
    if set.is_empty() {
        set.insert("sat".to_string());
    }
    let mut units: Vec<String> = set.into_iter().collect();
    units.sort_compact_by(|a, b| {
        cashu_unit_sort_key(a)
            .cmp(&cashu_unit_sort_key(b))
            .then_with(|| a.cmp(b))
    });
    units
}

/// Units the mint advertises for BOLT11 minting (NUT-04), falling back to
/// [`get_mint_available_units`] if capabilities are not cached yet.
pub fn get_mint_mintable_bolt11_units(mint_url: &str) -> Vec<String> {
    if let Some(caps) = super::signals::get_mint_capabilities(mint_url) {
        let mut units: Vec<String> = caps
            .mint_methods
            .iter()
            .filter(|(method, _)| method == "bolt11")
            .map(|(_, u)| normalize_cashu_unit(u))
            .filter(|u| !is_auth_unit(u))
            .collect();
        units.sort_compact_by(|a, b| {
            cashu_unit_sort_key(a)
                .cmp(&cashu_unit_sort_key(b))
                .then_with(|| a.cmp(b))
        });
        units.dedup();
        if !units.is_empty() {
            return units;
        }
    }
    get_mint_available_units(mint_url)
}

/// Units spendable for Lightning melt (NUT-05) on `mint_url`: funded units on
/// the mint (prioritized) intersected/augmented with advertised `melt_methods`.
pub fn get_mint_meltable_units(mint_url: &str) -> Vec<String> {
    let funded: Vec<String> = get_mint_balances_by_unit(mint_url)
        .into_iter()
        .map(|(u, _)| u)
        .collect();
    if let Some(caps) = super::signals::get_mint_capabilities(mint_url) {
        let meltable: std::collections::BTreeSet<String> = caps
            .melt_methods
            .iter()
            .filter(|(method, _)| method == "bolt11" || method == "bolt12")
            .map(|(_, u)| normalize_cashu_unit(u))
            .filter(|u| !is_auth_unit(u))
            .collect();
        if !meltable.is_empty() {
            let mut filtered: Vec<String> = funded
                .into_iter()
                .filter(|u| meltable.contains(u))
                .collect();
            if filtered.is_empty() {
                filtered = meltable.into_iter().collect();
            }
            filtered.sort_compact_by(|a, b| {
                cashu_unit_sort_key(a)
                    .cmp(&cashu_unit_sort_key(b))
                    .then_with(|| a.cmp(b))
            });
            filtered.dedup();
            return filtered;
        }
    }
    if !funded.is_empty() {
        funded
    } else {
        vec!["sat".to_string()]
    }
}

pub fn get_mint_proof_count(mint_url: &str) -> usize {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url))
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .count()
}

pub fn get_total_proof_count() -> usize {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .count()
}

/// Strictly read-only mint info fetch via the Cashu engine.
pub async fn get_mint_info(mint_url: &str) -> Result<MintInfoDisplay, String> {
    log::info!("Fetching mint info for: {}", mint_url);
    let normalized = normalize_mint_url(mint_url);
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    let mint_info = match engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintInfo {
        mint_url: normalized.clone(),
        read_only: true,
        proxy_url,
    })
    .await
    .map_err(|e| format!("Failed to fetch mint info: {}", e))?
    {
        CashuWorkerResponse::MintInfo { info: Some(info) } => info,
        CashuWorkerResponse::MintInfo { info: None } => {
            return Err("Mint returned empty info".to_string());
        }
        other => return Err(format!("Unexpected response fetching mint info: {other:?}")),
    };
    super::signals::set_mint_capabilities(&normalized, &mint_info);
    Ok(MintInfoDisplay {
        name: mint_info.name,
        description: mint_info.description,
        description_long: mint_info.description_long,
        supported_nuts: mint_info.supported_nuts,
        contact: mint_info.contact,
        motd: mint_info.motd,
        version: mint_info.version,
        supported_units: mint_info.supported_units,
        mint_methods: mint_info.mint_methods,
        melt_methods: mint_info.melt_methods,
        mpp_methods: mint_info.mpp_methods,
    })
}

/// Save keyset counters before removing a mint.
pub async fn backup_mint_counters(mint_url: &str) -> CashuResult<()> {
    log::info!("Backing up counters for mint: {}", mint_url);
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err(super::errors::CashuWalletError::Database(
            "Localstore not initialized".to_string(),
        ));
    }
    let counters = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::BackupMintCounters {
            mint_url: normalize_mint_url(mint_url),
        },
    )
    .await
    {
        Ok(CashuWorkerResponse::Counters { counters }) => counters,
        Ok(_) => Vec::new(),
        Err(e) => {
            log::warn!("Cannot backup counters for {}: {}", mint_url, e);
            return Ok(());
        }
    };
    if counters.is_empty() {
        log::debug!("No non-zero counters to backup for mint {}", mint_url);
        return Ok(());
    }
    let normalized_mint = normalize_mint_url(mint_url);
    let backup = CounterBackup {
        mint_url: normalized_mint.clone(),
        counters,
        created_at: now_secs(),
    };
    {
        let mut backups = COUNTER_BACKUPS.write();
        super::recovery::upsert_counter_backup(&mut backups, backup);
    }
    log::info!("Updated counter backup for mint {}", normalized_mint);
    if let Err(e) = super::recovery::persist_counter_backups().await {
        log::warn!(
            "Failed to persist counter backup for {}: {}",
            normalized_mint,
            e
        );
    }
    Ok(())
}

/// Restore keyset counters after re-adding a mint.
pub async fn restore_mint_counters(mint_url: &str) -> CashuResult<()> {
    let backup = {
        let backups = COUNTER_BACKUPS.peek();
        super::recovery::find_counter_backup(&backups, mint_url).cloned()
    };
    let Some(backup) = backup else {
        log::debug!("No counter backup found for mint {}", mint_url);
        return Ok(());
    };
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err(super::errors::CashuWalletError::Database(
            "Localstore not initialized".to_string(),
        ));
    }
    log::info!(
        "Restoring {} counter(s) for mint {}",
        backup.counters.len(),
        mint_url
    );
    engine_client::call_cashu_engine_str(CashuWorkerRequest::RestoreMintCounters {
        mint_url: normalize_mint_url(mint_url),
        counters: backup.counters,
    })
    .await
    .map_err(super::errors::CashuWalletError::Database)?;
    log::info!("Counter restore complete for mint {}", mint_url);
    Ok(())
}

/// Pure syntactic, SSRF (`is_public_host`), and Tor `.onion` policy check for Cashu mint URLs
/// (`W1-P1-04`, `P0-31`).
///
/// - Rejects embedded credentials, non-HTTP(S) schemes, bare `"onion"`, localhost/loopback,
///   RFC 1918 private networks, link-local/IMDS, ULA, and internal hostnames.
/// - Clearnet mints MUST use `https://`.
/// - `http://*.onion` and `https://*.onion` are permitted strictly when `allow_onion_proxy`
///   is `true` (native builds with an active Tor/SOCKS5 proxy).
pub(crate) fn validate_mint_url_policy(
    mint_url: &str,
    allow_onion_proxy: bool,
) -> Result<String, String> {
    use nostrblue_protocol::validation::is_public_host;
    use url::Url;

    let trimmed = mint_url.trim();
    if trimmed.is_empty() {
        return Err("Mint URL cannot be empty".to_string());
    }
    if let Some((scheme, _)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(format!(
                "Unsupported mint URL scheme '{scheme}': HTTPS is required"
            ));
        }
        let raw_url = Url::parse(trimmed).map_err(|e| format!("Invalid URL format: {}", e))?;
        if !raw_url.username().is_empty() || raw_url.password().is_some() {
            return Err("Mint URL must not contain embedded credentials".to_string());
        }
    }
    let normalized = normalize_mint_url(trimmed);
    let url = Url::parse(&normalized).map_err(|e| format!("Invalid URL format: {}", e))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Mint URL must not contain embedded credentials".to_string());
    }
    let host_norm = url
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        .unwrap_or_default();
    if host_norm.is_empty() || host_norm == "onion" {
        return Err("Invalid mint host".to_string());
    }
    let is_onion = host_norm.ends_with(".onion") && host_norm.len() > ".onion".len();
    if is_onion {
        if !allow_onion_proxy {
            return Err(
                "Onion (.onion) mint URLs require an active native Tor/SOCKS5 proxy".to_string(),
            );
        }
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err("Onion mint URL must use HTTP or HTTPS".to_string());
        }
    } else if url.scheme() != "https" {
        return Err("Mint URL must use HTTPS".to_string());
    }
    if !is_public_host(&url) {
        return Err("Private, loopback, or non-public mint addresses are not allowed".to_string());
    }
    Ok(normalized)
}

/// Validate a mint URL before it enters the wallet: SSRF-safe public HTTPS
/// (or native proxied `*.onion`) + NUT-04 & NUT-05.
pub async fn validate_mint_for_wallet(mint_url: &str) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    let allow_onion_proxy = matches!(
        crate::platform::http::active_socks5_proxy(),
        crate::platform::http::Socks5ProxyTarget::Socks5h { .. }
            | crate::platform::http::Socks5ProxyTarget::NonSocksProxy
    );
    #[cfg(target_arch = "wasm32")]
    let allow_onion_proxy = false;

    let mint_url = validate_mint_url_policy(mint_url, allow_onion_proxy)?;
    let mint_info = get_mint_info(&mint_url).await?;
    let has_nut4 = mint_info.supported_nuts.contains(&4);
    let has_nut5 = mint_info.supported_nuts.contains(&5);
    if !has_nut4 || !has_nut5 {
        return Err(format!(
            "Mint doesn't support required features. NUT-4: {}, NUT-5: {}",
            has_nut4, has_nut5,
        ));
    }
    Ok(())
}

pub async fn add_mint(mint_url: &str) -> Result<(), String> {
    let mint_url = normalize_mint_url(mint_url);
    log::info!("Adding mint: {}", mint_url);
    let existing_mints = get_mints();
    let normalized_existing: Vec<String> = existing_mints
        .iter()
        .map(|m| normalize_mint_url(m))
        .collect();
    if normalized_existing.contains(&mint_url) {
        return Err("Mint already exists in wallet".to_string());
    }
    validate_mint_for_wallet(&mint_url).await?;
    match check_keyset_collision(&mint_url).await {
        Ok(collisions) if !collisions.is_empty() => {
            let details: Vec<String> = collisions
                .iter()
                .map(|c| format!("{} (conflicts with {})", c.keyset_id, c.existing_mint))
                .collect();
            let msg = format!(
                "Cannot add mint {}: NUT-13 keyset ID collision detected with existing wallet mint(s): {}",
                mint_url,
                details.join(", ")
            );
            log::error!("{}", msg);
            return Err(msg);
        }
        Ok(_) => {
            log::debug!("No keyset collisions detected for {}", mint_url);
        }
        Err(e) => {
            log::warn!("Could not check for keyset collisions: {}", e);
        }
    }
    let _wallet_snapshot_guard = wallet_snapshot_publish_lock().lock().await;
    let (privkey, staged_mints) = {
        let state = WALLET_STATE.read();
        let wallet_state = state.as_ref().ok_or("Wallet not initialized")?;
        let normalized_existing: Vec<String> = wallet_state
            .mints
            .iter()
            .map(|m| normalize_mint_url(m))
            .collect();
        if normalized_existing.contains(&mint_url) {
            return Err("Mint already exists in wallet".to_string());
        }
        let privkey = wallet_state
            .privkey
            .clone()
            .ok_or("Wallet private key not available")?;
        let mut staged_mints = wallet_state.mints.clone();
        staged_mints.push(mint_url.clone());
        (privkey, staged_mints)
    };
    let wallet_snapshot_event = publish_wallet_snapshot(privkey.as_str(), &staged_mints).await?;
    match publish_or_queue_wallet_snapshot(wallet_snapshot_event).await {
        Ok(()) => {
            let mut state = WALLET_STATE.write();
            let wallet_state = state.as_mut().ok_or("Wallet not initialized")?;
            let normalized_existing: Vec<String> = wallet_state
                .mints
                .iter()
                .map(|m| normalize_mint_url(m))
                .collect();
            if !normalized_existing.contains(&mint_url) {
                wallet_state.mints.push(mint_url.clone());
            }
            log::info!("Published updated wallet event with new mint");
        }
        Err(e) => {
            log::error!("{e}");
            return Err(e);
        }
    }
    log::info!("Successfully added mint: {}", mint_url);
    if let Err(e) = restore_mint_counters(&mint_url).await {
        log::warn!("Failed to restore counters for {}: {}", mint_url, e);
    }
    let mint_url_owned = mint_url.clone();
    let session_gen = crate::stores::auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("cashu_restore_mint_proofs", async move {
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = restore_proofs_from_mint(&mint_url_owned).await {
            log::warn!(
                "Background restoration failed for {}: {}",
                mint_url_owned,
                e
            );
        }
    });
    Ok(())
}

pub(crate) async fn register_received_mint_in_wallet_state(mint_url: &str) -> Result<(), String> {
    let mint_url = normalize_mint_url(mint_url);
    let _wallet_snapshot_guard = wallet_snapshot_publish_lock().lock().await;
    let (privkey, staged_mints) = {
        let state = WALLET_STATE.read();
        let wallet_state = state.as_ref().ok_or("Wallet not initialized")?;
        if wallet_state.mints.iter().any(|m| mint_matches(m, &mint_url)) {
            return Ok(());
        }
        let privkey = wallet_state
            .privkey
            .clone()
            .ok_or("Wallet private key not available")?;
        let mut staged_mints = wallet_state.mints.clone();
        staged_mints.push(mint_url.clone());
        (privkey, staged_mints)
    };
    {
        let mut state = WALLET_STATE.write();
        if let Some(wallet_state) = state.as_mut()
            && !wallet_state.mints.iter().any(|m| mint_matches(m, &mint_url))
        {
            wallet_state.mints.push(mint_url.clone());
        }
    }
    let wallet_snapshot_event = publish_wallet_snapshot(privkey.as_str(), &staged_mints).await?;
    publish_or_queue_wallet_snapshot(wallet_snapshot_event).await?;
    log::info!(
        "Added newly received mint {} to WALLET_STATE and queued kind:17375 snapshot",
        mint_url
    );
    Ok(())
}

pub async fn restore_proofs_from_mint(mint_url: &str) -> CashuResult<u64> {
    let normalized_mint = normalize_mint_url(mint_url);
    let _lock_guard = try_acquire_mint_lock(&normalized_mint).ok_or_else(|| {
        super::errors::CashuWalletError::MintConnection {
            mint_url: normalized_mint.clone(),
            message: format!("Another operation is in progress for mint: {}", normalized_mint),
        }
    })?;
    log::info!("Starting proof restoration for mint: {}", normalized_mint);
    match super::recovery::restore_wallet_proofs_locked(&normalized_mint).await {
        Ok(restored_sats) => {
            if restored_sats > 0 {
                log::info!("Restored {} sats from mint {}", restored_sats, normalized_mint);
                if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&normalized_mint).await
                {
                    log::warn!("Failed to sync after restoration: {}", e);
                }
            } else {
                log::debug!("No proofs to restore from mint {}", normalized_mint);
            }
            Ok(restored_sats)
        }
        Err(e) => {
            log::warn!("Restore failed for mint {}: {}", normalized_mint, e);
            Err(super::errors::CashuWalletError::Engine(e))
        }
    }
}

pub async fn remove_mint(mint_url: &str) -> Result<(usize, u64), String> {
    let normalized_mint_url = normalize_mint_url(mint_url);
    let _mint_lock_guard = try_acquire_mint_lock(&normalized_mint_url).ok_or_else(|| {
        format!(
            "Operation already in progress for mint: {}",
            normalized_mint_url
        )
    })?;
    if let Err(e) = backup_mint_counters(&normalized_mint_url).await {
        log::warn!(
            "Failed to backup counters for {}: {}",
            normalized_mint_url,
            e
        );
    }
    log::info!("Removing mint: {}", normalized_mint_url);
    let _wallet_snapshot_guard = wallet_snapshot_publish_lock().lock().await;
    let (event_ids_to_delete, total_amount, token_count) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &normalized_mint_url))
            .collect();
        let event_ids: Vec<String> = mint_tokens.iter().map(|t| t.event_id.clone()).collect();
        let amount: u64 = mint_tokens
            .iter()
            .filter(|t| normalize_cashu_unit(&t.unit) == "sat")
            .flat_map(|t| &t.proofs)
            .map(|p| p.amount)
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        (event_ids, amount, mint_tokens.len())
    };
    log::info!(
        "Found {} token events worth {} sats to remove",
        token_count,
        total_amount
    );
    let (wallet_privkey, remaining_mints) = {
        let state_read = WALLET_STATE.read();
        let wallet_state = state_read.as_ref().ok_or("Wallet not initialized")?;
        let privkey = wallet_state
            .privkey
            .clone()
            .ok_or("Wallet private key not available")?;
        let mut remaining_mints = wallet_state.mints.clone();
        remaining_mints.retain(|m| !mint_matches(m, &normalized_mint_url));
        (privkey, remaining_mints)
    };
    let client = nostr_client::NOSTR_CLIENT.read().as_ref().cloned();
    let wallet_snapshot_event =
        publish_wallet_snapshot(wallet_privkey.as_str(), &remaining_mints).await?;
    publish_or_queue_wallet_snapshot(wallet_snapshot_event).await?;
    log::info!("Published or queued updated wallet event after mint removal");
    if !event_ids_to_delete.is_empty() {
        let mut parsed_ids = Vec::new();
        for event_id in &event_ids_to_delete {
            match nostr::event::EventId::parse(event_id) {
                Ok(parsed) => parsed_ids.push(parsed),
                Err(error) => {
                    log::debug!(
                        "Skipping non-Nostr token event ID {} during mint removal deletion tagging: {}",
                        event_id,
                        error
                    );
                }
            }
        }
        if !parsed_ids.is_empty() {
            let reason = format!("Removed mint: {}", normalized_mint_url);
            let deletion_builder =
                super::events::build_token_deletion_event_builder(&parsed_ids, &reason);
            if let Some(_client) = client.as_ref() {
                match crate::stores::publish_queue::signing::sign_event_builder(
                    deletion_builder.clone(),
                )
                .await
                {
                    Ok(signed_event) => {
                        crate::stores::publish_queue::enqueue(
                            signed_event,
                            crate::stores::publish_queue::types::QueueEventType::Cashu,
                            None,
                            HashMap::new(),
                        )
                        .await;
                        log::info!(
                            "Queued deletion event for {} token events",
                            event_ids_to_delete.len()
                        );
                    }
                    Err(e) => {
                        log::warn!("Failed to sign deletion event, queuing unsigned: {}", e);
                        queue_mint_deletion_event_durably(deletion_builder)
                            .await
                            .map_err(|queue_err| {
                                format!(
                                    "Failed to queue mint deletion event for retry: {}",
                                    queue_err
                                )
                            })?;
                    }
                }
            } else {
                log::warn!("Client not initialized, queuing deletion event for retry");
                queue_mint_deletion_event_durably(deletion_builder)
                    .await
                    .map_err(|queue_err| {
                        format!(
                            "Failed to queue mint deletion event for retry: {}",
                            queue_err
                        )
                    })?;
            }
        }
    }
    let pending_event_ids_to_remove: Vec<String> = PENDING_NOSTR_EVENTS
        .read()
        .iter()
        .filter(|event| {
            event
                .mint_url
                .as_ref()
                .is_some_and(|mint| mint_matches(mint, &normalized_mint_url))
        })
        .map(|event| event.id.clone())
        .collect();
    if cashu_cdk_bridge::is_wallet_engine_ready() {
        for event_id in &pending_event_ids_to_remove {
            engine_client::remove_pending_event(event_id)
                .await
                .map_err(|e| format!("Failed to remove pending mint event {}: {}", event_id, e))?;
        }
        if let Err(e) = engine_client::call_cashu_engine_str(CashuWorkerRequest::RemoveMint {
            mint_url: normalized_mint_url.clone(),
        })
        .await
        {
            log::warn!(
                "Failed to remove mint {} from Cashu engine: {}",
                normalized_mint_url,
                e
            );
        }
    }
    {
        PENDING_NOSTR_EVENTS.write().retain(|event| {
            !event
                .mint_url
                .as_ref()
                .is_some_and(|mint| mint_matches(mint, &normalized_mint_url))
        });
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens_write = data.write();
        tokens_write.retain(|t| !mint_matches(&t.mint, &normalized_mint_url));
    }
    {
        let mut state_write = WALLET_STATE.write();
        let wallet_state = state_write.as_mut().ok_or("Wallet not initialized")?;
        wallet_state
            .mints
            .retain(|m| !mint_matches(m, &normalized_mint_url));
    }
    super::proofs::rebuild_proof_event_map();
    super::signals::update_wallet_balances();
    log::info!(
        "Removed mint {} ({} sats)",
        normalized_mint_url,
        total_amount
    );
    Ok((token_count, total_amount))
}

async fn reconcile_after_consolidation(
    mint_url: &str,
    unit_str: &str,
    currency_unit: &CashuCurrencyUnit,
    event_secrets_before: &[(String, Vec<String>)],
) -> Result<(usize, u64), String> {
    let non_spent = get_non_spent_proofs_for_mint(mint_url, currency_unit.clone()).await?;
    let proofs_after = non_spent.unspent.len();
    let after_amount: u64 = non_spent
        .unspent
        .iter()
        .map(|p| p.amount)
        .fold(0u64, u64::saturating_add);
    let retained_secrets: std::collections::HashSet<String> = non_spent
        .unspent
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let mut replacement_tokens = build_preserved_non_unspent_tokens(
        mint_url,
        unit_str,
        event_secrets_before,
        &non_spent.non_unspent,
        &non_spent.protected_secrets,
    );
    let mut replacement_published = false;
    if !non_spent.unspent.is_empty() {
        let del_candidates = safe_nip09_deletion_event_ids(
            event_secrets_before,
            &retained_secrets,
            &non_spent.protected_secrets,
            true,
        );
        let event_id = match super::events::publish_token_event(
            mint_url,
            unit_str,
            &non_spent.unspent,
            del_candidates,
            None,
        )
        .await
        {
            Ok(id) => {
                log::info!("Queued consolidation token event: {}", id);
                replacement_published = true;
                id
            }
            Err(e) => {
                log::warn!(
                    "Consolidation succeeded at {} but NIP-60 publish failed ({}); recording local placeholder for orphan sync",
                    mint_url,
                    e
                );
                format!("pending_{}", uuid::Uuid::new_v4())
            }
        };
        replacement_tokens.push(TokenData {
            event_id,
            mint: mint_url.to_string(),
            unit: unit_str.to_string(),
            proofs: non_spent.unspent,
            created_at: now_secs(),
        });
    } else {
        replacement_published = true;
    }
    let safe_deletions = safe_nip09_deletion_event_ids(
        event_secrets_before,
        &retained_secrets,
        &non_spent.protected_secrets,
        replacement_published,
    );
    let event_ids_to_replace: Vec<String> = event_secrets_before
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    if let Err(e) =
        super::internal::replace_mint_tokens_atomically(replacement_tokens, &event_ids_to_replace)
    {
        log::error!("Failed to update WALLET_TOKENS after consolidation: {}", e);
    } else {
        super::proofs::rebuild_proof_event_map();
    }
    if !safe_deletions.is_empty()
        && let Err(e) =
            super::events::publish_token_deletion(&safe_deletions, "Consolidated token").await
    {
        log::error!("Failed to queue deletion event after consolidation: {}", e);
    }
    super::signals::update_wallet_balances();
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await {
        log::warn!(
            "Failed to sync WalletRepository state after consolidation: {}",
            e
        );
    }
    Ok((proofs_after, after_amount))
}

/// Consolidate proofs for a single `(mint_url, unit)` pair via swap.
pub async fn consolidate_proofs_unit(
    mint_url: String,
    unit: &str,
) -> Result<ConsolidationResult, String> {
    let mint_url = normalize_mint_url(&mint_url);
    let unit_str = normalize_cashu_unit(unit);
    if is_auth_unit(&unit_str) {
        return Err("NUT-22 auth proofs cannot be consolidated".to_string());
    }
    log::info!(
        "Consolidating {} proofs for mint: {}",
        unit_str,
        mint_url
    );
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Localstore not initialized - cannot safely persist proofs".to_string());
    }
    let ui_unspent_dtos = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        let mut unspent_dtos = Vec::new();
        for token in tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &mint_url) && normalize_cashu_unit(&t.unit) == unit_str)
        {
            for proof in token.proofs.iter().filter(|p| p.state == ProofState::Unspent) {
                unspent_dtos.push(proof_data_to_dto(proof));
            }
        }
        if unspent_dtos.is_empty() {
            return Err(format!(
                "No spendable {} proofs found to consolidate",
                unit_str
            ));
        }
        unspent_dtos
    };
    let event_secrets_before = snapshot_mint_event_secrets(&mint_url, &unit_str);
    let currency_unit = CashuCurrencyUnit::from_unit_str(&unit_str);
    inject_proofs_to_engine(&mint_url, &unit_str, ui_unspent_dtos, true).await?;
    let before_non_spent = get_non_spent_proofs_for_mint(&mint_url, currency_unit.clone()).await?;
    let all_proofs: Vec<ProofData> = before_non_spent.unspent;
    let proofs_before = all_proofs.len();
    if proofs_before <= 8 {
        log::info!(
            "Wallet already optimized for {} ({}) with {} proofs",
            mint_url,
            unit_str,
            proofs_before
        );
        return Ok(ConsolidationResult {
            unit: unit_str,
            proofs_before,
            proofs_after: proofs_before,
            fee_paid: 0,
        });
    }
    let total_amount: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    log::info!(
        "Consolidating {} unspent proofs worth {}",
        proofs_before,
        format_cashu_amount(total_amount, &unit_str)
    );
    let tx_id = format!("swap_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount: total_amount,
        unit: unit_str.clone(),
        operation_type: OperationType::Swap,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let mut in_flight_guard = InFlightGuard::new(tx_id.clone());
    let total_batches = all_proofs.chunks(BATCH_PROOF_SIZE).count();
    for (batch_idx, proof_batch) in all_proofs.chunks(BATCH_PROOF_SIZE).enumerate() {
        let batch_amount: u64 = proof_batch
            .iter()
            .map(|p| p.amount)
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        log::debug!(
            "Swapping batch {}/{} with {} proofs ({})",
            batch_idx + 1,
            total_batches,
            proof_batch.len(),
            format_cashu_amount(batch_amount, &unit_str)
        );
        let batch_dtos: Vec<CashuProofDto> = proof_batch.iter().map(proof_data_to_dto).collect();
        if let Err(e) = engine_client::call_cashu_engine_str(CashuWorkerRequest::SwapProofs {
            mint_url: mint_url.clone(),
            unit: unit_str.clone(),
            proofs: batch_dtos.clone(),
            amount: None,
            conditions: None,
            include_fee: false,
            batch_size: BATCH_PROOF_SIZE,
            split_target_none: true,
        })
        .await
        {
            log::warn!(
                "Swap failed on batch {}/{}, syncing proof states with mint: {}",
                batch_idx + 1,
                total_batches,
                e
            );
            let mut has_spent = false;
            match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
                mint_url: mint_url.clone(),
                proofs: batch_dtos,
                fallback_individual: false,
            })
            .await
            {
                Ok(CashuWorkerResponse::ProofStates { states }) => {
                    let aligned = super::utils::align_proof_states_by_y(
                        proof_batch,
                        |p| p.secret.as_str(),
                        &states,
                    );
                    has_spent = aligned
                        .iter()
                        .any(|(_, s)| *s == Some(CashuProofState::Spent));
                }
                Ok(_) => {}
                Err(sync_err) => {
                    log::warn!("NUT-07 check failed: {}", sync_err);
                }
            }
            if batch_idx > 0 || has_spent {
                log::warn!(
                    "Partial consolidation state change ({} batch(es) succeeded, has_spent={}); reconciling WALLET_TOKENS and NIP-60",
                    batch_idx,
                    has_spent
                );
                if let Err(rec_err) = reconcile_after_consolidation(
                    &mint_url,
                    &unit_str,
                    &currency_unit,
                    &event_secrets_before,
                )
                .await
                {
                    log::warn!(
                        "Failed to reconcile wallet state after partial consolidation: {}",
                        rec_err
                    );
                }
            }
            return Err(format!(
                "Swap failed on batch {}/{}: {}",
                batch_idx + 1,
                total_batches,
                e,
            ));
        }
    }
    super::signals::remove_in_flight_send_request(&tx_id);
    in_flight_guard.dismiss();
    let (proofs_after, after_amount) = reconcile_after_consolidation(
        &mint_url,
        &unit_str,
        &currency_unit,
        &event_secrets_before,
    )
    .await?;
    let fee_paid = total_amount.saturating_sub(after_amount);
    log::info!(
        "Consolidation complete ({}): {} -> {} proofs (fee paid: {})",
        unit_str,
        proofs_before,
        proofs_after,
        format_cashu_amount(fee_paid, &unit_str)
    );
    Ok(ConsolidationResult {
        unit: unit_str,
        proofs_before,
        proofs_after,
        fee_paid,
    })
}

/// Consolidate proofs for a mint across its units (returning the primary unit result;
/// prefer [`consolidate_proofs_unit`] for explicit single-unit consolidation).
pub async fn consolidate_proofs(mint_url: String) -> Result<ConsolidationResult, String> {
    let mint_url = normalize_mint_url(&mint_url);
    let units: Vec<String> = get_mint_proof_counts_by_unit(&mint_url)
        .into_iter()
        .map(|(u, _)| u)
        .collect();
    if units.is_empty() {
        return Err("No spendable proofs found to consolidate".to_string());
    }
    let mut primary: Option<ConsolidationResult> = None;
    for unit in units {
        let res = consolidate_proofs_unit(mint_url.clone(), &unit).await?;
        if primary.is_none() || unit == "sat" {
            primary = Some(res);
        }
    }
    primary.ok_or_else(|| "No spendable proofs found to consolidate".to_string())
}

/// Consolidate all `(mint, unit)` buckets across all configured mints, returning
/// one `(mint_url, ConsolidationResult)` entry per consolidated unit bucket.
pub async fn consolidate_all_mints() -> Result<Vec<(String, ConsolidationResult)>, String> {
    let mints = get_mints();
    if mints.is_empty() {
        return Ok(vec![]);
    }
    let mut output = Vec::new();
    for mint in mints {
        let units: Vec<String> = get_mint_proof_counts_by_unit(&mint)
            .into_iter()
            .map(|(u, _)| u)
            .collect();
        for unit in units {
            match consolidate_proofs_unit(mint.clone(), &unit).await {
                Ok(r) => output.push((mint.clone(), r)),
                Err(e) => log::warn!("Failed to consolidate {} ({}): {}", mint, unit, e),
            }
        }
    }
    Ok(output)
}

fn sort_discovered_mints_by_wot(mints: &mut [DiscoveredMint]) {
    mints.sort_compact_by(|a, b| {
        b.followed_recommender_count
            .cmp(&a.followed_recommender_count)
            .then_with(|| b.recommendation_count.cmp(&a.recommendation_count))
            .then_with(|| a.url.cmp(&b.url))
    });
}

fn upsert_discovered_mint_recommendation(
    mints_by_url: &mut HashMap<String, DiscoveredMint>,
    raw_url: &str,
    recommender: String,
    content: String,
    is_followed: bool,
) {
    let norm_url = normalize_mint_url(raw_url);
    if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
        return;
    }
    let recommendation = MintRecommendation {
        recommender: recommender.clone(),
        content,
    };
    if let Some(mint) = mints_by_url.get_mut(&norm_url) {
        if !mint.recommenders.contains(&recommender) {
            mint.recommenders.push(recommender);
            mint.recommendation_count += 1;
            if is_followed {
                mint.followed_recommender_count += 1;
            }
            mint.recommendations.push(recommendation);
        }
    } else {
        mints_by_url.insert(
            norm_url.clone(),
            DiscoveredMint {
                url: norm_url,
                name: None,
                description: None,
                nuts: None,
                network: Some("mainnet".to_string()),
                mint_pubkey: None,
                author_pubkey: String::new(),
                recommendation_count: 1,
                followed_recommender_count: usize::from(is_followed),
                recommenders: vec![recommender],
                recommendations: vec![recommendation],
            },
        );
    }
}

/// Discover mints via NIP-87 announcements and recommendations.
pub async fn discover_mints() -> Result<Vec<DiscoveredMint>, String> {
    log::info!("Discovering mints via NIP-87");
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    nostr_client::ensure_relays_ready(&client).await;
    let mint_filter = Filter::new().kind(Kind::from(38172)).limit(50);
    let recommendation_filter = Filter::new()
        .kind(Kind::from(38000))
        .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_K, "38172")
        .limit(100);
    let mint_events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![mint_filter, recommendation_filter]),
        crate::stores::nostr_client::FetchProfile::Discovery,
    )
    .await
    .map_err(|e| format!("Failed to fetch mint events: {}", e))?;
    let recommendation_events: std::collections::BTreeSet<nostr::event::Event> = mint_events
        .iter()
        .filter(|e| e.kind.as_u16() == 38000)
        .cloned()
        .collect();
    let mint_events: std::collections::BTreeSet<nostr::event::Event> = mint_events
        .into_iter()
        .filter(|e| e.kind.as_u16() == 38172)
        .collect();
    log::info!(
        "Found {} mint announcements, {} recommendations",
        mint_events.len(),
        recommendation_events.len()
    );
    let mut mints_by_url: HashMap<String, DiscoveredMint> = HashMap::new();
    for event in mint_events.iter() {
        let raw_url = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"u") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let Some(raw_url) = raw_url else { continue };
        let url = normalize_mint_url(&raw_url);
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let mint_pubkey = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"d") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let nuts = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"nuts") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let network = event.tags.iter().find_map(|tag| {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"n") {
                values.get(1).map(|s| s.to_string())
            } else {
                None
            }
        });
        let (name, description) = if !event.content.is_empty() {
            if let Ok(metadata) = serde_json::from_str::<serde_json::Value>(&event.content) {
                (
                    metadata
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    metadata
                        .get("about")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                )
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        mints_by_url
            .entry(url.clone())
            .and_modify(|existing| {
                if existing.name.is_none() {
                    existing.name = name.clone();
                }
                if existing.description.is_none() {
                    existing.description = description.clone();
                }
                if existing.nuts.is_none() {
                    existing.nuts = nuts.clone();
                }
                if existing.network.is_none() {
                    existing.network = network.clone();
                }
                if existing.mint_pubkey.is_none() {
                    existing.mint_pubkey = mint_pubkey.clone();
                }
                if existing.author_pubkey.is_empty() {
                    existing.author_pubkey = event.pubkey.to_hex();
                }
            })
            .or_insert_with(|| DiscoveredMint {
                url,
                name,
                description,
                nuts,
                network,
                mint_pubkey,
                author_pubkey: event.pubkey.to_hex(),
                recommendation_count: 0,
                followed_recommender_count: 0,
                recommenders: Vec::new(),
                recommendations: Vec::new(),
            });
    }
    for event in recommendation_events.iter() {
        for tag in event.tags.iter() {
            let values: Vec<&str> = tag.as_slice().iter().map(|s| s.as_str()).collect();
            if values.first() == Some(&"u")
                && let Some(raw_url) = values.get(1)
            {
                let is_cashu = values.get(2).map(|t| *t == "cashu").unwrap_or(true);
                if is_cashu && raw_url.trim().starts_with("http") {
                    let recommender = event.pubkey.to_hex();
                    let is_followed = nostr_client::is_following_cached(&recommender);
                    upsert_discovered_mint_recommendation(
                        &mut mints_by_url,
                        raw_url,
                        recommender,
                        event.content.clone(),
                        is_followed,
                    );
                }
            }
        }
    }
    let mut mints: Vec<DiscoveredMint> = mints_by_url.into_values().collect();
    sort_discovered_mints_by_wot(&mut mints);
    log::info!("Discovered {} unique mints", mints.len());
    Ok(mints)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof_with_id(id: &str) -> ProofData {
        ProofData {
            id: id.to_string(),
            amount: 1,
            secret: "test-secret".to_string(),
            c: "02".to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: super::super::types::ProofState::Unspent,
            transaction_id: None,
            state_set_at: None,
        }
    }

    const KEYSET_ID_V1: &str = "009a1f293253e41e";
    const KEYSET_ID_V2: &str = "01adc013fa9d85171586660abab27579888611659d357bc86bc09cb26eee8bc035";

    #[test]
    fn nip87_discovery_normalizes_urls_and_ranks_by_wot_then_count_then_url() {
        let mut by_url = HashMap::new();
        // Same mint with and without trailing slash must merge cleanly.
        upsert_discovered_mint_recommendation(
            &mut by_url,
            "https://mint-a.example/",
            "pk_followed_1".to_string(),
            "Trusted".to_string(),
            true,
        );
        upsert_discovered_mint_recommendation(
            &mut by_url,
            "https://mint-a.example",
            "pk_other_1".to_string(),
            "Good".to_string(),
            false,
        );
        // Sybil mint with many unfollowed recommenders must rank BELOW WoT-recommended mint.
        for i in 0..10 {
            upsert_discovered_mint_recommendation(
                &mut by_url,
                "https://sybil.example/",
                format!("pk_sybil_{i}"),
                String::new(),
                false,
            );
        }
        // Tie-breaker test on URL.
        upsert_discovered_mint_recommendation(
            &mut by_url,
            "https://z-mint.example",
            "pk_x".to_string(),
            String::new(),
            false,
        );
        upsert_discovered_mint_recommendation(
            &mut by_url,
            "https://a-mint.example",
            "pk_y".to_string(),
            String::new(),
            false,
        );

        let mut mints: Vec<DiscoveredMint> = by_url.into_values().collect();
        sort_discovered_mints_by_wot(&mut mints);
        assert_eq!(mints.len(), 4);
        assert_eq!(mints[0].url, "https://mint-a.example");
        assert_eq!(mints[0].followed_recommender_count, 1);
        assert_eq!(mints[0].recommendation_count, 2);
        assert_eq!(mints[1].url, "https://sybil.example");
        assert_eq!(mints[1].recommendation_count, 10);
        assert_eq!(mints[2].url, "https://a-mint.example");
        assert_eq!(mints[3].url, "https://z-mint.example");
    }

    #[test]
    fn accepts_keyset_ids_in_cdks_string_form() {
        assert!(is_valid_keyset_id(KEYSET_ID_V1));
        assert!(is_valid_keyset_id(KEYSET_ID_V2));
        assert_eq!(
            extract_keyset_id_from_proof(&proof_with_id(KEYSET_ID_V1)).as_deref(),
            Some(KEYSET_ID_V1)
        );
        assert_eq!(
            extract_keyset_id_from_proof(&proof_with_id(KEYSET_ID_V2)).as_deref(),
            Some(KEYSET_ID_V2)
        );
        assert!(is_valid_keyset_id(&KEYSET_ID_V1.to_uppercase()));
    }

    #[test]
    fn rejects_keyset_ids_without_the_version_prefix() {
        let v1_body = &KEYSET_ID_V1[2..];
        let v2_body = &KEYSET_ID_V2[2..];
        assert!(!is_valid_keyset_id(v1_body));
        assert!(!is_valid_keyset_id(v2_body));
        assert!(extract_keyset_id_from_proof(&proof_with_id(v1_body)).is_none());
        assert!(extract_keyset_id_from_proof(&proof_with_id(v2_body)).is_none());
    }

    #[test]
    fn rejects_non_hex_and_wrong_length_keyset_ids() {
        assert!(!is_valid_keyset_id("009a1f293253e41z"));
        assert!(!is_valid_keyset_id("009a1f293253e41_"));
        assert!(!is_valid_keyset_id("009a1f293253e4é"));
        assert!(!is_valid_keyset_id("009a1f293253e4"));
        assert!(!is_valid_keyset_id("009a1f293253e41ee"));
        assert!(!is_valid_keyset_id(
            "01adc013fa9d85171586660abab27579888611659d357bc86bc09cb26eee8bc03"
        ));
        assert!(!is_valid_keyset_id(
            "01adc013fa9d85171586660abab27579888611659d357bc86bc09cb26eee8bc0355"
        ));
        assert!(!is_valid_keyset_id(""));
        assert!(extract_keyset_id_from_proof(&proof_with_id("")).is_none());
        assert!(extract_keyset_id_from_proof(&proof_with_id("009a1f293253e41z")).is_none());
    }

    #[test]
    fn mint_url_policy_enforces_public_hosts_and_proxied_onion_only() {
        // Public clearnet HTTPS succeeds regardless of proxy mode.
        assert_eq!(
            validate_mint_url_policy("https://mint.example.com/", false).unwrap(),
            "https://mint.example.com"
        );
        assert_eq!(
            validate_mint_url_policy("mint.example.com", false).unwrap(),
            "https://mint.example.com"
        );
        // Clearnet HTTP is rejected.
        assert!(validate_mint_url_policy("http://mint.example.com", false).is_err());
        assert!(validate_mint_url_policy("http://mint.example.com", true).is_err());
        // Non-HTTP(S) schemes and embedded credentials are rejected.
        assert!(validate_mint_url_policy("ftp://mint.example.com", false).is_err());
        assert!(validate_mint_url_policy("https://user:pass@mint.example.com", false).is_err());

        // SSRF blocklist: loopback, RFC 1918, link-local/IMDS, IPv6 ULA/loopback, internal TLDs.
        for ssrf in [
            "http://localhost:3338",
            "https://localhost:3338",
            "http://127.0.0.1:3338",
            "https://127.0.0.1:3338",
            "http://[::1]:3338",
            "https://[::1]:3338",
            "https://10.0.0.1",
            "https://172.16.0.1",
            "https://192.168.1.10",
            "https://169.254.169.254/latest/meta-data",
            "https://[fc00::1]",
            "https://[fe80::1]",
            "https://mint.local",
            "https://mint.internal",
            "https://mint.localhost",
            "http://onion",
            "https://onion",
            "http://.onion",
        ] {
            assert!(
                validate_mint_url_policy(ssrf, false).is_err(),
                "must reject non-public mint URL (no proxy): {ssrf}"
            );
            assert!(
                validate_mint_url_policy(ssrf, true).is_err(),
                "must reject non-public mint URL (with proxy): {ssrf}"
            );
        }

        // `.onion` mints: blocked without active native Tor/SOCKS5 proxy, allowed with proxy.
        for onion in [
            "http://abcdef1234567890.onion",
            "https://abcdef1234567890.onion",
            "http://abcdef1234567890.onion:3338/",
        ] {
            assert!(
                validate_mint_url_policy(onion, false).is_err(),
                "must reject .onion mint without active proxy: {onion}"
            );
            assert!(
                validate_mint_url_policy(onion, true).is_ok(),
                "must allow .onion mint with active proxy: {onion}"
            );
        }
    }
}
