//! NIP-61 Nutzap Implementation
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, collect_p2pk_signing_keys_hex, ensure_mint_in_engine,
    parse_cashu_p2pk_pubkey, safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
    MintNonSpentProofs,
};
use super::nutzap_signals::*;
use super::proofs::{dto_to_proof_data, proof_data_to_dto};
use super::signals::{try_acquire_mint_lock, WALLET_STATE, WALLET_TOKENS};
use super::types::{
    ProofData, TokenData, WalletHistoryStoreStoreExt, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::notification_dispatcher::DispatcherHandle;
use crate::stores::subscription_manager::{subscribe_target_with_id, SubTarget};
use crate::stores::{auth_store, cashu_cdk_bridge, nostr_client};
use crate::utils::format::safe_slice;
use dioxus::prelude::*;
use nostr::prelude::{EventId, Filter, Kind, PublicKey, Tag, Timestamp};
use nostr_sdk::prelude::SubscriptionId;
use nostrblue_protocol::cashu_types::{
    derive_nutzap_p2pk_pubkey_hex, format_cashu_amount, is_auth_unit,
    is_valid_compressed_secp256k1_pubkey_hex, normalize_cashu_unit, parse_cashu_p2pk_pubkey_hex,
    verify_cashu_p2bk_lock_hex, CashuProofDto, CashuProofInfoDto, CashuSpendingConditionsSpec,
    CashuWorkerRequest, CashuWorkerResponse,
};
use serde::{Deserialize, Serialize};

const MAX_NUTZAP_RELAYS: usize = 8;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NutzapInfo {
    pub pubkey: String,
    pub p2pk_pubkey: String,
    pub mints: Vec<NutzapMint>,
    pub relays: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NutzapMint {
    pub url: String,
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingNutzap {
    pub event_id: String,
    pub sender_pubkey: String,
    pub amount: u64,
    pub mint_url: String,
    pub unit: String,
    pub comment: Option<String>,
    pub target_event_id: Option<String>,
    pub target_kind: Option<u16>,
    pub proofs_json: Vec<String>,
    pub status: NutzapStatus,
    pub received_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NutzapStatus {
    Pending,
    Redeeming,
    Redeemed,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct NutzapSendResult {
    pub amount: u64,
    pub fee: u64,
}

#[derive(Clone, Debug)]
pub struct NutzapRedeemResult {
    pub amount: u64,
}

/// Get the P2PK pubkey for receiving nutzaps (`02` + 32-byte x-only hex).
pub fn get_nutzap_p2pk_pubkey() -> Result<String, String> {
    let wallet_state = WALLET_STATE.read();
    let state = wallet_state.as_ref().ok_or("Wallet not initialized")?;
    let privkey = state
        .privkey
        .as_ref()
        .ok_or("Wallet private key not available")?;
    derive_nutzap_p2pk_pubkey_hex(privkey)
}

/// Build NIP-61 `kind:10019` tags:
/// - Deduplicated `["relay", url]` tags
/// - Multi-unit grouped `["mint", url, unit1, unit2, ...]` tags per NIP-61
/// - `["pubkey", "<64-char-xonly-hex>"]` (stripping Cashu's `"02"` prefix)
fn build_nutzap_info_tags(
    mints: &[NutzapMint],
    relays: &[String],
    p2pk_pubkey: &str,
) -> Vec<Tag> {
    let mut tags = Vec::new();
    let mut seen_relays: Vec<String> = Vec::new();
    for relay in relays {
        let trimmed = relay.trim();
        if !trimmed.is_empty() && !seen_relays.iter().any(|r| r == trimmed) {
            seen_relays.push(trimmed.to_string());
            tags.push(Tag::custom("relay", [trimmed]));
        }
    }
    let mut grouped_mints: Vec<(String, Vec<String>)> = Vec::new();
    for mint in mints {
        let url = mint.url.trim();
        if url.is_empty() {
            continue;
        }
        let unit = normalize_cashu_unit(&mint.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        if let Some((_, units)) = grouped_mints
            .iter_mut()
            .find(|(existing_url, _)| mint_matches(existing_url, url))
        {
            if !units.iter().any(|u| u == &unit) {
                units.push(unit);
            }
        } else {
            grouped_mints.push((url.to_string(), vec![unit]));
        }
    }
    for (url, units) in grouped_mints {
        let mut values = Vec::with_capacity(1 + units.len());
        values.push(url);
        values.extend(units);
        tags.push(Tag::custom("mint", values));
    }
    // NIP-61: `kind:10019` `pubkey` MUST be the 64-char x-only Nostr pubkey;
    // senders prepend `"02"` when P2PK-locking Cashu proofs.
    let p2pk_lower = p2pk_pubkey.trim().to_ascii_lowercase();
    let xonly_pubkey = p2pk_lower
        .strip_prefix("02")
        .or_else(|| p2pk_lower.strip_prefix("03"))
        .unwrap_or(&p2pk_lower);
    tags.push(Tag::custom("pubkey", [xonly_pubkey]));
    tags
}

/// Filter to verified `Kind::CashuNutZapInfo` events authored by `expected_pubkey`
/// and pick the newest using NIP-01 tie-break (`created_at` desc, `id` asc).
fn select_newest_nutzap_info_event(
    events: impl IntoIterator<Item = nostr::event::Event>,
    expected_pubkey: PublicKey,
) -> Option<nostr::event::Event> {
    events
        .into_iter()
        .filter(|e| {
            e.kind == Kind::CashuNutZapInfo
                && e.pubkey == expected_pubkey
                && e.verify().is_ok()
        })
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
}

/// Validate and bound declared `kind:10019` relay URLs before adding to the pool.
fn filter_connectable_nutzap_relays(relays: &[String]) -> Vec<nostr::types::url::RelayUrl> {
    let mut out = Vec::new();
    for raw in relays {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !crate::stores::relay::coverage::is_connectable_relay_url(trimmed) {
            log::warn!("Skipping non-connectable nutzap relay URL: {}", trimmed);
            continue;
        }
        if let Ok(url) = nostr::types::url::RelayUrl::parse(trimmed)
            && !out.contains(&url)
        {
            out.push(url);
            if out.len() >= MAX_NUTZAP_RELAYS {
                break;
            }
        }
    }
    out
}

/// Validate a `kind:9321` nutzap event envelope (kind, BIP-340 signature, and
/// `["p", expected_recipient]` tag).
fn validate_nutzap_event_envelope(
    event: &nostr::event::Event,
    expected_recipient: PublicKey,
) -> Result<(), String> {
    if event.kind != Kind::CashuNutZap {
        return Err(format!(
            "Unexpected kind {} for nutzap event (expected {})",
            event.kind.as_u16(),
            Kind::CashuNutZap.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid signature on nutzap event: {}", e))?;
    if !event
        .tags
        .public_keys()
        .any(|pk| pk == expected_recipient)
    {
        return Err(format!(
            "Nutzap event {} missing recipient p-tag for {}",
            event.id.to_hex(),
            expected_recipient.to_hex()
        ));
    }
    Ok(())
}

pub async fn publish_nutzap_info(
    mints: Vec<NutzapMint>,
    relays: Vec<String>,
) -> Result<String, String> {
    let _signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let canonical_pubkey = pubkey.to_hex();
    let p2pk_pubkey = get_nutzap_p2pk_pubkey()?;
    let tags = build_nutzap_info_tags(&mints, &relays, &p2pk_pubkey);
    let builder = nostr::event::EventBuilder::new(Kind::CashuNutZapInfo, "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Cashu,
    )
    .await
    .map_err(|e| format!("Failed to sign nutzap info: {}", e))?;
    let event_id = event.id.to_hex();
    log::info!("Queued nutzap info event: {}", event_id);
    let info = NutzapInfo {
        pubkey: canonical_pubkey.clone(),
        p2pk_pubkey,
        mints,
        relays,
    };
    *MY_NUTZAP_INFO.write() = Some(info.clone());
    *NUTZAP_ENABLED.write() = true;
    cache_nutzap_info(canonical_pubkey, info);
    Ok(event_id)
}

pub async fn fetch_nutzap_info(pubkey: &str) -> Result<NutzapInfo, String> {
    let pubkey_parsed = PublicKey::parse(pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let canonical_pubkey = pubkey_parsed.to_hex();
    if let Some(cached) = get_cached_nutzap_info(&canonical_pubkey) {
        log::debug!("Using cached nutzap info for {}", canonical_pubkey);
        return Ok(cached);
    }
    let filter = Filter::new()
        .author(pubkey_parsed)
        .kind(Kind::CashuNutZapInfo);
    // Use the unified `nostr_client::fetch` facade so user relays are waited on
    // BEFORE acquiring the client (R7).
    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch nutzap info: {}", e))?;
    let event = select_newest_nutzap_info_event(events, pubkey_parsed)
        .ok_or_else(|| format!("No nutzap info found for {}", pubkey))?;
    let info =
        parse_nutzap_info_event(&event, &canonical_pubkey).inspect(|info: &NutzapInfo| {
            cache_nutzap_info(canonical_pubkey.clone(), info.clone());
        })?;
    Ok(info)
}

pub(crate) fn parse_nutzap_info_event(
    event: &nostr::event::Event,
    expected_pubkey: &str,
) -> Result<NutzapInfo, String> {
    if event.kind != Kind::CashuNutZapInfo {
        return Err(format!(
            "Unexpected kind {} for nutzap info event (expected {})",
            event.kind.as_u16(),
            Kind::CashuNutZapInfo.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid signature on nutzap info event: {}", e))?;
    let expected_pk = PublicKey::parse(expected_pubkey)
        .map_err(|e| format!("Invalid expected pubkey '{}': {}", expected_pubkey, e))?;
    if event.pubkey != expected_pk {
        return Err(format!(
            "Nutzap info event authored by {}, expected {}",
            event.pubkey.to_hex(),
            expected_pk.to_hex()
        ));
    }
    let canonical_pubkey = expected_pk.to_hex();
    let mut p2pk_pubkey = None;
    let mut mints: Vec<NutzapMint> = Vec::new();
    let mut relays = Vec::new();
    for tag in event.tags.iter() {
        let tag_kind = tag.kind().to_string();
        let tag_content = tag.content();
        match tag_kind.as_str() {
            "pubkey" => {
                if let Some(content) = tag_content {
                    p2pk_pubkey = Some(content.to_string());
                }
            }
            "mint" => {
                if let Some(content) = tag_content {
                    // NIP-61: preserve the exact mint URL string declared in
                    // the recipient's `kind:10019` for the outgoing `u` tag,
                    // while still using `mint_matches` (normalized) for matching
                    // and deduplication.
                    let raw_url = content.trim().to_string();
                    if raw_url.is_empty() {
                        continue;
                    }
                    let raw_units = tag.as_slice().get(2..).unwrap_or(&[]);
                    let mut pushed = false;
                    for raw_unit in raw_units {
                        let trimmed = raw_unit.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let unit = normalize_cashu_unit(trimmed);
                        if is_auth_unit(&unit) {
                            continue;
                        }
                        if !mints
                            .iter()
                            .any(|m| mint_matches(&m.url, &raw_url) && normalize_cashu_unit(&m.unit) == unit)
                        {
                            mints.push(NutzapMint {
                                url: raw_url.clone(),
                                unit,
                            });
                        }
                        pushed = true;
                    }
                    if !pushed
                        && !mints.iter().any(|m| {
                            mint_matches(&m.url, &raw_url) && m.unit.eq_ignore_ascii_case("sat")
                        })
                    {
                        mints.push(NutzapMint {
                            url: raw_url,
                            unit: "sat".to_string(),
                        });
                    }
                }
            }
            "relay" => {
                if let Some(content) = tag_content {
                    relays.push(content.to_string());
                }
            }
            _ => {}
        }
    }
    let raw_p2pk_pubkey = p2pk_pubkey
        .ok_or_else(|| format!("Nutzap info missing P2PK pubkey for {}", expected_pubkey))?;
    let p2pk_pubkey = parse_cashu_p2pk_pubkey_hex(&raw_p2pk_pubkey).map_err(|e| {
        format!(
            "Invalid P2PK pubkey format for {}: {} (got '{}', {} chars)",
            expected_pubkey,
            e,
            safe_slice(&raw_p2pk_pubkey, 16),
            raw_p2pk_pubkey.len(),
        )
    })?;
    if mints.is_empty() {
        return Err(format!("Nutzap info has no mints for {}", expected_pubkey));
    }
    Ok(NutzapInfo {
        pubkey: canonical_pubkey,
        p2pk_pubkey,
        mints,
        relays,
    })
}

pub async fn restore_nutzap_state() {
    if MY_NUTZAP_INFO.peek().is_some() {
        return;
    }
    if !*nostr_client::HAS_SIGNER.peek() {
        return;
    }
    let session_gen = auth_store::session_generation();
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(8),
        "cashu::restore_nutzap_state",
    )
    .await;
    if !auth_store::session_current(session_gen)
        || !*nostr_client::HAS_SIGNER.peek()
        || !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
    {
        return;
    }
    if MY_NUTZAP_INFO.peek().is_some() {
        return;
    }
    let Some(pubkey) = auth_store::get_pubkey() else {
        return;
    };
    let mut info: Option<NutzapInfo> = None;
    if let Some(client) = nostr_client::get_client()
        && let Ok(pubkey_parsed) = PublicKey::parse(&pubkey)
    {
        let filter = Filter::new()
            .author(pubkey_parsed)
            .kind(Kind::CashuNutZapInfo)
            .limit(5);
        if let Ok(events) = client.database().query(filter).await
            && let Some(event) = select_newest_nutzap_info_event(events, pubkey_parsed)
        {
            match parse_nutzap_info_event(&event, &pubkey) {
                Ok(parsed) => info = Some(parsed),
                Err(e) => log::debug!("Boot 10019 DB parse failed: {e}"),
            }
        }
    }
    if info.is_none() {
        match fetch_nutzap_info(&pubkey).await {
            Ok(fetched) => info = Some(fetched),
            Err(e) => {
                log::info!("No published nutzap info to restore (receiving stays off): {e}");
                return;
            }
        }
    }
    if !auth_store::session_current(session_gen) {
        return;
    }
    let Some(info) = info else { return };
    log::info!(
        "Restoring nutzap receiving state from kind:10019 ({} mints)",
        info.mints.len()
    );
    *MY_NUTZAP_INFO.write() = Some(info);
    *NUTZAP_ENABLED.write() = true;
    if let Err(e) = start_nutzap_subscription().await {
        log::warn!("Failed to restart nutzap subscription after restore: {e}");
    }
    match fetch_pending_nutzaps().await {
        Ok(n) if n > 0 => log::info!("Backfilled {n} pending nutzap(s) after restore"),
        _ => {}
    }
}

pub async fn validate_nutzap_recipient(pubkey: &str) -> Result<NutzapMint, String> {
    let info = fetch_nutzap_info(pubkey).await?;
    validate_nutzap_recipient_with_info(&info)
}

pub fn validate_nutzap_recipient_with_info(info: &NutzapInfo) -> Result<NutzapMint, String> {
    validate_nutzap_recipient_for_amount(info, 1)
}

pub fn validate_nutzap_recipient_for_amount(
    info: &NutzapInfo,
    min_amount: u64,
) -> Result<NutzapMint, String> {
    validate_nutzap_recipient_for_amount_unit(info, min_amount, Some("sat"))
}

/// Find the best shared `(mint, unit)` accepting `min_amount` in `required_unit`
/// (or any non-auth unit when `required_unit` is `None`).
pub fn validate_nutzap_recipient_for_amount_unit(
    info: &NutzapInfo,
    min_amount: u64,
    required_unit: Option<&str>,
) -> Result<NutzapMint, String> {
    let norm_required = required_unit.map(normalize_cashu_unit);
    if let Some(ref req) = norm_required
        && is_auth_unit(req)
    {
        return Err("NUT-22 auth unit cannot be sent as a nutzap".to_string());
    }
    let our_mints = super::get_mints();
    let mut best_funded: Option<(NutzapMint, u64)> = None;
    let mut best_shared: Option<(NutzapMint, u64)> = None;
    for their_mint in &info.mints {
        let mint_unit = normalize_cashu_unit(&their_mint.unit);
        if is_auth_unit(&mint_unit) {
            continue;
        }
        if let Some(ref req) = norm_required
            && &mint_unit != req
        {
            continue;
        }
        let their_url = normalize_mint_url(&their_mint.url);
        if !our_mints
            .iter()
            .any(|our_mint| mint_matches(our_mint, &their_url))
        {
            continue;
        }
        let bal = super::mint_mgmt::get_mint_unit_spendable_balance(&their_url, &mint_unit);
        let normalized_entry = NutzapMint {
            url: their_mint.url.clone(),
            unit: mint_unit,
        };
        if bal >= min_amount && best_funded.as_ref().is_none_or(|(_, b)| bal > *b) {
            best_funded = Some((normalized_entry.clone(), bal));
        }
        if best_shared.as_ref().is_none_or(|(_, b)| bal > *b) {
            best_shared = Some((normalized_entry, bal));
        }
    }
    if let Some((mint, bal)) = best_funded {
        log::debug!(
            "Selected compatible mint+unit: {} ({}) with {} spendable",
            mint.url,
            mint.unit,
            format_cashu_amount(bal, &mint.unit)
        );
        return Ok(mint);
    }
    if let Some((mint, bal)) = best_shared {
        return Err(format!(
            "Insufficient spendable balance on shared mint {} ({}): have {}, need {}",
            mint.url,
            mint.unit,
            format_cashu_amount(bal, &mint.unit),
            format_cashu_amount(min_amount, &mint.unit)
        ));
    }
    Err(format!(
        "No compatible mint+unit found. Recipient accepts: {:?}",
        info.mints
            .iter()
            .map(|m| format!("{}:{}", m.url, m.unit))
            .collect::<Vec<_>>(),
    ))
}

pub async fn send_nutzap(
    recipient_pubkey: &str,
    amount: u64,
    target_event_id: Option<&str>,
    target_kind: Option<u16>,
    comment: Option<&str>,
) -> Result<NutzapSendResult, String> {
    send_nutzap_unit(
        recipient_pubkey,
        amount,
        "sat",
        target_event_id,
        target_kind,
        comment,
    )
    .await
}

/// Send a NIP-61 nutzap in an explicit currency unit (e.g. `"sat"`, `"usd"`, `"eur"`).
pub async fn send_nutzap_unit(
    recipient_pubkey: &str,
    amount: u64,
    unit: &str,
    target_event_id: Option<&str>,
    target_kind: Option<u16>,
    comment: Option<&str>,
) -> Result<NutzapSendResult, String> {
    if amount == 0 {
        return Err("Cannot send zero amount nutzap".to_string());
    }
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth unit cannot be sent as a nutzap".to_string());
    }
    log::info!(
        "Sending {} nutzap to {}",
        format_cashu_amount(amount, &norm_unit),
        safe_slice(recipient_pubkey, 8)
    );
    let recipient_info = fetch_nutzap_info(recipient_pubkey).await?;
    let compatible_mint =
        validate_nutzap_recipient_for_amount_unit(&recipient_info, amount, Some(&norm_unit))?;
    let mint_url = normalize_mint_url(&compatible_mint.url);
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation in progress for mint: {}", mint_url))?;
    let all_proofs = get_proofs_for_mint(&mint_url, &norm_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {} tokens found for compatible mint", norm_unit));
    }
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, v| acc.saturating_add(v));
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {}, Required: {}",
            format_cashu_amount(total_available, &norm_unit),
            format_cashu_amount(amount, &norm_unit),
        ));
    }
    let recipient_p2pk = parse_cashu_p2pk_pubkey(&recipient_info.p2pk_pubkey)
        .map_err(|e| format!("Invalid recipient P2PK pubkey: {}", e))?;
    let spending_conditions = CashuSpendingConditionsSpec {
        data_pubkey_hex: recipient_p2pk,
        locktime: None,
        pubkeys_hex: None,
        refund_keys_hex: None,
        num_sigs: None,
        sig_all: false,
        num_sigs_refund: None,
    };
    let _signer =
        crate::stores::signer::get_signer().ok_or("No signer available - cannot send nutzap")?;
    let _pubkey = auth_store::get_pubkey().ok_or("Not authenticated - cannot send nutzap")?;
    let client = nostr_client::get_client()
        .ok_or("Nostr client not initialized - cannot send nutzap")?;
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    let proof_dtos: Vec<CashuProofDto> = all_proofs.iter().map(proof_data_to_dto).collect();
    let send_res = match engine_client::call_cashu_engine_str(CashuWorkerRequest::SendTokens {
        mint_url: mint_url.clone(),
        unit: norm_unit.clone(),
        amount,
        proofs: proof_dtos,
        conditions: Some(spending_conditions),
        signing_keys_hex,
        use_p2bk: false,
        include_fee: true,
        exact_amount: true,
        memo: None,
        rebind_saga_operation: true,
    })
    .await
    .map_err(|e| format!("Failed to send nutzap: {}", e))?
    {
        CashuWorkerResponse::SendResult { result } => result,
        other => return Err(format!("Unexpected response sending nutzap: {other:?}")),
    };
    let operation_id = send_res.operation_id;
    let fee_u64 = send_res.fee_sats;
    let recovery_token = Some(send_res.token_string);
    let send_secrets: std::collections::HashSet<String> = send_res
        .sent_proofs
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let MintNonSpentProofs {
        unspent,
        non_unspent,
        mut protected_secrets,
    } = MintNonSpentProofs::from_partition(send_res.non_spent);
    for s in &send_secrets {
        protected_secrets.remove(s);
    }
    let keep_proofs: Vec<ProofData> = unspent
        .into_iter()
        .filter(|p| !send_secrets.contains(&p.secret))
        .collect();
    let event_secrets = snapshot_mint_event_secrets(&mint_url, &norm_unit);
    let deleted_event_ids = update_local_state_after_nutzap_send(
        &mint_url,
        &norm_unit,
        &keep_proofs,
        &non_unspent,
        &event_secrets,
        &protected_secrets,
    )
    .await?;
    let mut tags = Vec::new();
    for proof_json in &send_res.sent_proofs_json {
        tags.push(Tag::custom("proof", [proof_json.as_str()]));
    }
    // NIP-61: `u` tag MUST preserve the exact mint URL declared by the
    // recipient's `kind:10019` (while `mint_url` is normalized for engine/localstore).
    tags.push(Tag::custom("u", [compatible_mint.url.as_str()]));
    tags.push(Tag::custom("unit", [norm_unit.as_str()]));
    let recipient_nostr_pubkey = PublicKey::parse(recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {}", e))?;
    tags.push(Tag::public_key(recipient_nostr_pubkey));
    if let Some(target_id) = target_event_id
        && let Ok(event_id) = EventId::from_hex(target_id)
    {
        tags.push(Tag::event(event_id));
        if let Some(kind) = target_kind {
            tags.push(Tag::custom("k", [kind.to_string().as_str()]));
        }
    }
    let content = comment.unwrap_or("");
    let builder = nostr::event::EventBuilder::new(Kind::CashuNutZap, content).tags(tags);
    let signed_event =
        match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
            Ok(e) => e,
            Err(e) => {
                log::error!(
                    "Failed to sign kind-9321 nutzap after send saga {} ({}).",
                    operation_id,
                    e
                );
                let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await;
                let formatted = format_cashu_amount(amount, &norm_unit);
                return Err(match recovery_token {
                    Some(tok) => format!(
                        "Signing the nutzap event failed ({e}), but the {formatted} locked token was preserved in your send history so funds were not lost. You can share this token directly with the recipient: {tok}"
                    ),
                    None => format!("Signing the nutzap event failed ({e})."),
                });
            }
        };
    let mut recipient_relay_urls: Vec<String> =
        filter_connectable_nutzap_relays(&recipient_info.relays)
            .into_iter()
            .map(|url| url.to_string())
            .collect();
    if recipient_relay_urls.is_empty() {
        // NIP-61 fallback: when `kind:10019` omits relays, fall back to the
        // recipient's NIP-65 (`kind:10002`) read relays so the nutzap reaches
        // relays the recipient monitors.
        if let Ok(meta) =
            crate::stores::relay::nip65::fetch_relay_list(recipient_nostr_pubkey, client.clone())
                .await
        {
            recipient_relay_urls = meta
                .relays
                .into_iter()
                .filter(|r| r.read)
                .map(|r| r.url)
                .collect();
        }
    }
    let event_id = signed_event.id.to_hex();
    if !recipient_relay_urls.is_empty() {
        crate::stores::publish_queue::enqueue_targeted(
            signed_event,
            crate::stores::publish_queue::types::QueueEventType::Cashu,
            recipient_relay_urls,
            std::collections::HashMap::new(),
        )
        .await?;
    } else {
        crate::stores::publish_queue::enqueue(
            signed_event,
            crate::stores::publish_queue::types::QueueEventType::Cashu,
            None,
            std::collections::HashMap::new(),
        )
        .await;
    }
    log::info!("Queued nutzap event: {}", event_id);
    if let Err(e) = super::events::create_history_event_with_unit(
        "out",
        amount,
        &norm_unit,
        vec![],
        deleted_event_ids,
    )
    .await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync wallet state after nutzap: {}", e);
    }
    Ok(NutzapSendResult {
        amount,
        fee: fee_u64,
    })
}

struct SubscriptionGuard;
impl SubscriptionGuard {
    fn new() -> Self {
        Self
    }
}
impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        *NUTZAP_SUBSCRIPTION_ACTIVE.write() = false;
        log::debug!("Nutzap subscription guard dropped, flag cleared");
    }
}

const TRANSIENT_PATTERNS: &[&str] = &[
    "network",
    "timeout",
    "connection",
    "unavailable",
    "temporary",
    "relay",
    "http",
    "fetch",
    "websocket",
];

const PERMANENT_PATTERNS: &[&str] = &[
    "tokenalreadyspent",
    "invalidproofs",
    "keysetnotfound",
    "alreadyspent",
    "expired",
    "malformed",
];

fn is_transient_error(err: &str) -> bool {
    let normalized: String = err
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if PERMANENT_PATTERNS.iter().any(|p| normalized.contains(p)) {
        return false;
    }
    if TRANSIENT_PATTERNS.iter().any(|p| normalized.contains(p)) {
        return true;
    }
    true
}

pub async fn start_nutzap_subscription() -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached - cannot start nutzap subscription".to_string());
    }
    let my_info = MY_NUTZAP_INFO
        .peek()
        .clone()
        .ok_or("Nutzap info not published - enable receiving first")?;
    let my_pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let my_pubkey =
        PublicKey::parse(&my_pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    {
        let mut active = NUTZAP_SUBSCRIPTION_ACTIVE.write();
        if *active {
            log::debug!("Nutzap subscription already active");
            return Ok(());
        }
        *active = true;
    }
    let filter = Filter::new().kind(Kind::CashuNutZap).pubkey(my_pubkey);
    let declared_relays = my_info.relays.clone();
    log::info!(
        "Starting nutzap subscription (declared kind-10019 relays: {})",
        declared_relays.len()
    );
    let sub_session_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("nutzap_subscription", async move {
        let _guard = SubscriptionGuard::new();
        crate::stores::relay::wait_for_user_relays(
            std::time::Duration::from_secs(8),
            "cashu::start_nutzap_subscription",
        )
        .await;
        if !auth_store::session_current(sub_session_gen)
            || !*nostr_client::HAS_SIGNER.peek()
            || !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
        {
            return;
        }
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => {
                log::error!("Client not initialized for nutzap subscription");
                return;
            }
        };
        let mut targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
        for url in filter_connectable_nutzap_relays(&declared_relays) {
            if !auth_store::session_current(sub_session_gen) {
                return;
            }
            let _ = client
                .add_relay(url.clone())
                .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                .await;
            let _ = client.connect_relay(url.clone()).await;
            targets.push((url, vec![filter.clone()]));
        }
        if !auth_store::session_current(sub_session_gen) {
            return;
        }
        let sub_target = if targets.is_empty() {
            SubTarget::Auto(filter)
        } else {
            SubTarget::Targeted(targets)
        };
        let sub_id = SubscriptionId::generate();
        let Some((handle, mut events)) = DispatcherHandle::create(sub_id.clone()) else {
            log::error!("Nutzap subscription: notification dispatcher not available");
            return;
        };
        if let Err(e) = subscribe_target_with_id(&client, sub_target, None, sub_id.clone()).await {
            log::error!("Failed to subscribe to nutzaps: {}", e);
            handle.unregister().await;
            return;
        }
        log::info!("Nutzap subscription started: {:?}", sub_id);
        while let Some(event) = events.recv().await {
            if !auth_store::session_current(sub_session_gen) {
                log::info!("Nutzap subscription stopping after session change/logout");
                break;
            }
            if event.kind == Kind::CashuNutZap
                && let Err(e) = process_nutzap_event(&event).await
            {
                log::warn!("Failed to process nutzap {}: {}", event.id.to_hex(), e);
            }
        }
        handle.unregister().await;
        let _ = client.unsubscribe(&sub_id).await;
    });
    Ok(())
}

pub async fn process_nutzap_event(event: &nostr::event::Event) -> Result<bool, String> {
    log::info!("Processing nutzap event: {}", event.id.to_hex());
    let my_pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let my_pubkey = PublicKey::parse(&my_pubkey_str)
        .map_err(|e| format!("Invalid local pubkey: {}", e))?;
    validate_nutzap_event_envelope(event, my_pubkey)?;
    let mut proofs_json = Vec::new();
    let mut mint_url = None;
    let mut unit = "sat".to_string();
    let mut target_event_id = None;
    let mut target_kind = None;
    for tag in event.tags.iter() {
        let tag_kind = tag.kind().to_string();
        let tag_content = tag.content();
        match tag_kind.as_str() {
            "proof" => {
                if let Some(content) = tag_content {
                    proofs_json.push(content.to_string());
                }
            }
            "u" => {
                if let Some(content) = tag_content {
                    mint_url = Some(normalize_mint_url(content));
                }
            }
            "unit" => {
                if let Some(content) = tag_content {
                    unit = normalize_cashu_unit(content);
                }
            }
            "e" => {
                if let Some(content) = tag_content {
                    target_event_id = Some(content.to_string());
                }
            }
            "k" => {
                if let Some(content) = tag_content {
                    target_kind = content.parse().ok();
                }
            }
            _ => {}
        }
    }
    let mint_url = mint_url.ok_or("Nutzap missing mint URL")?;
    let unit = normalize_cashu_unit(&unit);
    if is_auth_unit(&unit) {
        return Err("Nutzap uses unsupported NUT-22 auth unit".to_string());
    }
    {
        let my_info = MY_NUTZAP_INFO.peek();
        if let Some(info) = my_info.as_ref() {
            let accepted = info.mints.iter().any(|m| {
                super::utils::mint_matches(&m.url, &mint_url)
                    && normalize_cashu_unit(&m.unit) == unit
            });
            if !accepted {
                return Err(format!(
                    "Nutzap from unaccepted mint/unit: {} (unit: {})",
                    mint_url, unit,
                ));
            }
        } else {
            return Err("Nutzap info not configured - cannot validate mint".to_string());
        }
    }
    if proofs_json.is_empty() {
        return Err("Nutzap contains no proofs".to_string());
    }
    let mut amount = 0u64;
    for proof_json in &proofs_json {
        if let Ok(proof) = serde_json::from_str::<serde_json::Value>(proof_json)
            && let Some(amt) = proof.get("amount").and_then(|a| a.as_u64())
        {
            amount = amount.saturating_add(amt);
        }
    }
    let my_p2pk = get_nutzap_p2pk_pubkey()?;
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    validate_nutzap_p2pk_with_keys(&proofs_json, &my_p2pk, &signing_keys_hex)?;
    let pending = PendingNutzap {
        event_id: event.id.to_hex(),
        sender_pubkey: event.pubkey.to_hex(),
        amount,
        mint_url,
        unit,
        comment: if event.content.is_empty() {
            None
        } else {
            Some(event.content.clone())
        },
        target_event_id,
        target_kind,
        proofs_json,
        status: NutzapStatus::Pending,
        received_at: event.created_at.as_secs(),
    };
    let was_added = add_pending_nutzap(pending.clone());
    if was_added && *NUTZAP_AUTO_REDEEM.peek() {
        let redeem_session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind("nutzap_auto_redeem", async move {
            if !auth_store::session_current(redeem_session_gen) {
                return;
            }
            match redeem_nutzap(&pending.event_id).await {
                Ok(result) => {
                    log::info!(
                        "Auto-redeemed nutzap: {}",
                        format_cashu_amount(result.amount, &pending.unit)
                    );
                }
                Err(e) => {
                    if !auth_store::session_current(redeem_session_gen) {
                        return;
                    }
                    let current_status = get_pending_nutzap_status(&pending.event_id);
                    if !matches!(current_status, Some(NutzapStatus::Pending)) {
                        log::debug!(
                            "Nutzap {} status changed during redeem (now {:?}), skipping update",
                            pending.event_id,
                            current_status
                        );
                        return;
                    }
                    if is_transient_error(&e) {
                        log::warn!(
                            "Transient error auto-redeeming nutzap {}, will retry: {}",
                            pending.event_id,
                            e
                        );
                    } else {
                        log::error!(
                            "Permanent error auto-redeeming nutzap {}: {}",
                            pending.event_id,
                            e
                        );
                        update_pending_nutzap_status(&pending.event_id, NutzapStatus::Failed(e));
                    }
                }
            }
        });
    }
    Ok(was_added)
}

#[cfg(test)]
fn validate_nutzap_p2pk(proofs_json: &[String], our_p2pk: &str) -> Result<(), String> {
    validate_nutzap_p2pk_with_keys(proofs_json, our_p2pk, &[])
}

fn validate_nutzap_p2pk_with_keys(
    proofs_json: &[String],
    our_p2pk: &str,
    signing_keys_hex: &[String],
) -> Result<(), String> {
    let our_p2pk_lower = our_p2pk.to_lowercase();
    if !is_valid_compressed_secp256k1_pubkey_hex(&our_p2pk_lower) {
        return Err("Invalid local P2PK pubkey".to_string());
    }
    let our_xonly = &our_p2pk_lower[2..];

    for proof_json in proofs_json {
        let proof: serde_json::Value =
            serde_json::from_str(proof_json).map_err(|e| format!("Invalid proof JSON: {}", e))?;
        let secret_str = proof
            .get("secret")
            .and_then(|s| s.as_str())
            .ok_or("Proof missing secret")?;
        let secret: serde_json::Value = serde_json::from_str(secret_str)
            .map_err(|e| format!("Invalid secret format: {}", e))?;
        let secret_kind = secret
            .get(0)
            .and_then(|k| k.as_str())
            .ok_or("Secret missing kind")?;
        if secret_kind != "P2PK" {
            return Err("Proof is not P2PK locked".to_string());
        }
        let nonce = secret
            .get(1)
            .and_then(|obj| obj.get("nonce"))
            .and_then(|n| n.as_str())
            .ok_or("P2PK secret missing nonce")?;
        if nonce.is_empty() {
            return Err("P2PK nonce is empty".to_string());
        }
        let locked_pubkey = secret
            .get(1)
            .and_then(|obj| obj.get("data"))
            .and_then(|d| d.as_str())
            .ok_or("P2PK secret missing pubkey data")?
            .to_lowercase();
        if locked_pubkey.len() != 66 {
            return Err(format!(
                "Invalid pubkey length: {} (expected 66)",
                locked_pubkey.len()
            ));
        }
        if !is_valid_compressed_secp256k1_pubkey_hex(&locked_pubkey) {
            return Err(format!(
                "Invalid compressed SEC1 P2PK pubkey '{}'",
                &locked_pubkey[..2]
            ));
        }
        let p2pk_e = match proof.get("p2pk_e") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(raw_e)) => {
                let trimmed = raw_e.trim().to_ascii_lowercase();
                if !is_valid_compressed_secp256k1_pubkey_hex(&trimmed) {
                    return Err(format!(
                        "Invalid compressed SEC1 p2pk_e ephemeral pubkey (len={})",
                        trimmed.len()
                    ));
                }
                Some(trimmed)
            }
            Some(_) => {
                return Err(
                    "Invalid p2pk_e field on nutzap proof (expected compressed pubkey hex)"
                        .to_string(),
                );
            }
        };
        if let Some(ref ephemeral_pubkey_hex) = p2pk_e {
            // NUT-28 Pay-to-Blinded-Key (P2BK): `data` holds `P' = P + r*G`
            // blinded with `p2pk_e`. Verify via pure-secp256k1 NUT-28 unblinding
            // against our local P2PK signing keys (slot 0) so valid P2BK nutzaps
            // are accepted while unowned/spoofed ones are rejected upfront.
            let matches_p2bk = signing_keys_hex.iter().any(|sk_hex| {
                verify_cashu_p2bk_lock_hex(sk_hex, ephemeral_pubkey_hex, &locked_pubkey, 0)
            });
            if !matches_p2bk {
                return Err(format!(
                    "P2BK lock doesn't match our signing keys. Locked: {}, p2pk_e: {}",
                    safe_slice(&locked_pubkey, 16),
                    safe_slice(ephemeral_pubkey_hex, 16),
                ));
            }
        } else {
            let locked_xonly = &locked_pubkey[2..];
            if locked_xonly != our_xonly {
                let matches_signing_key = signing_keys_hex
                    .iter()
                    .filter_map(|hex_sk| derive_nutzap_p2pk_pubkey_hex(hex_sk).ok())
                    .any(|pk| pk.len() == 66 && &pk[2..] == locked_xonly);
                let matches_legacy = matches_signing_key
                    || crate::stores::onboarding::load_legacy_cashu_p2pk_privkeys()
                        .iter()
                        .filter_map(|hex_sk| derive_nutzap_p2pk_pubkey_hex(&hex_sk.0).ok())
                        .any(|pk| pk.len() == 66 && &pk[2..] == locked_xonly);
                if !matches_legacy {
                    return Err(format!(
                        "P2PK lock doesn't match our pubkey. Expected: {}, Got: {}",
                        our_p2pk_lower, locked_pubkey,
                    ));
                }
            }
        }
        if let Some(tags) = secret
            .get(1)
            .and_then(|obj| obj.get("tags"))
            .and_then(|t| t.as_array())
        {
            let mut has_locktime = false;
            let mut locktime_val: Option<u64> = None;
            let mut has_refund = false;
            for tag in tags {
                let Some(arr) = tag.as_array() else { continue };
                let Some(tag_name) = arr.first().and_then(|v| v.as_str()) else {
                    continue;
                };
                match tag_name {
                    "n_sigs" => {
                        let n = arr
                            .get(1)
                            .and_then(|v| v.as_str())
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(1);
                        if n > 1 {
                            return Err(format!("Unsupported P2PK n_sigs={n} (>1) on nutzap proof"));
                        }
                    }
                    "sigflag" => {
                        if arr.get(1).and_then(|v| v.as_str()) == Some("SIG_ALL") {
                            return Err(
                                "Unsupported SIG_ALL spending condition on nutzap proof"
                                    .to_string(),
                            );
                        }
                    }
                    "locktime" => {
                        has_locktime = true;
                        locktime_val = arr
                            .get(1)
                            .and_then(|v| v.as_str())
                            .and_then(|s| s.parse::<u64>().ok());
                    }
                    "refund" if arr.len() > 1 => {
                        has_refund = true;
                    }
                    _ => {}
                }
            }
            if has_locktime {
                let now = crate::platform::timestamp::now_secs();
                if locktime_val.is_none_or(|lt| lt <= now.saturating_add(60)) {
                    return Err(
                        "Nutzap proof has unparseable, expired, or imminent locktime".to_string()
                    );
                }
            } else if has_refund {
                return Err("Nutzap proof has refund tag without valid locktime".to_string());
            }
        }
    }
    Ok(())
}

async fn redeem_nutzap_inner(
    pending: &PendingNutzap,
    event_id: &str,
) -> Result<NutzapRedeemResult, String> {
    let mint_url = &pending.mint_url;
    let _lock_guard = try_acquire_mint_lock(mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    if signing_keys_hex.is_empty() {
        return Err("No P2PK signing keys available - cannot redeem nutzap".to_string());
    }
    ensure_mint_in_engine(mint_url).await?;
    let unit = normalize_cashu_unit(&pending.unit);
    if is_auth_unit(&unit) {
        return Err("NUT-22 auth unit cannot be redeemed into spendable wallet".to_string());
    }
    let receive_res =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::ReceiveProofsJson {
            mint_url: normalize_mint_url(mint_url),
            unit: unit.clone(),
            proofs_json: pending.proofs_json.clone(),
            signing_keys_hex,
            preimages: Vec::new(),
            memo: None,
        })
        .await
        .map_err(|e| format!("Failed to receive nutzap: {}", e))?
        {
            CashuWorkerResponse::ReceiveResult { result } => result,
            other => return Err(format!("Unexpected response redeeming nutzap: {other:?}")),
        };
    let amount = receive_res.amount;
    log::info!(
        "Received {} from nutzap",
        format_cashu_amount(amount, &unit)
    );
    let proof_data: Vec<ProofData> = receive_res
        .new_proofs
        .iter()
        .map(dto_to_proof_data)
        .collect();
    if proof_data.is_empty() {
        log::warn!(
            "Receive returned {} but no new proofs found in database",
            format_cashu_amount(amount, &unit)
        );
        return Err("Receive succeeded but no new proofs found".to_string());
    }
    let new_event_id = match publish_redeemed_token_event(mint_url, &unit, &proof_data).await
    {
        Ok(id) => id,
        Err(e) => {
            log::warn!(
                "Nutzap redeemed ({}) but NIP-60 publish failed ({}); recording local pending placeholder for orphan sync",
                format_cashu_amount(amount, &unit),
                e
            );
            format!("pending_{}", uuid::Uuid::new_v4())
        }
    };
    let token = TokenData {
        event_id: new_event_id.clone(),
        mint: mint_url.to_string(),
        unit: unit.clone(),
        proofs: proof_data.clone(),
        created_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = super::signals::atomic_token_replace(vec![token], &[]) {
        log::error!("Failed atomic token replace: {}", e);
        if let Err(sync_err) = cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await {
            log::warn!(
                "Failed to sync wallet state after atomic_token_replace error: {}",
                sync_err
            );
        }
        return Err(format!("Failed to update wallet tokens: {}", e));
    }
    super::proofs::register_proofs_in_event_map(&new_event_id, &proof_data);
    super::signals::update_wallet_balances();
    if !new_event_id.starts_with("pending_")
        && let Err(e) = super::events::create_history_event_for_redemption(
            "in",
            amount,
            &unit,
            vec![new_event_id.clone()],
            vec![],
            vec![event_id.to_string()],
            Some(&pending.sender_pubkey),
        )
        .await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await {
        log::warn!("Failed to sync wallet state after nutzap redeem: {}", e);
    }
    Ok(NutzapRedeemResult { amount })
}

pub async fn redeem_nutzap(event_id: &str) -> Result<NutzapRedeemResult, String> {
    log::info!("Redeeming nutzap: {}", event_id);
    let pending = {
        let mut pending_list = PENDING_NUTZAPS.write();
        let Some(entry) = pending_list.iter_mut().find(|n| n.event_id == event_id) else {
            return Err(format!("Pending nutzap not found: {}", event_id));
        };
        match &entry.status {
            NutzapStatus::Redeeming => {
                return Err(format!("Nutzap {} is already being redeemed", event_id));
            }
            NutzapStatus::Redeemed => {
                return Err(format!("Nutzap {} has already been redeemed", event_id));
            }
            NutzapStatus::Pending | NutzapStatus::Failed(_) => {
                entry.status = NutzapStatus::Redeeming;
                entry.clone()
            }
        }
    };
    match redeem_nutzap_inner(&pending, event_id).await {
        Ok(result) => {
            update_pending_nutzap_status(event_id, NutzapStatus::Redeemed);
            record_redeemed_nutzap_id(event_id);
            remove_pending_nutzap(event_id);
            Ok(result)
        }
        Err(e) => {
            if is_transient_error(&e) {
                log::warn!(
                    "Transient error redeeming nutzap {}, reverting to Pending: {}",
                    event_id,
                    e
                );
                update_pending_nutzap_status(event_id, NutzapStatus::Pending);
            } else {
                log::error!("Permanent error redeeming nutzap {}: {}", event_id, e);
                update_pending_nutzap_status(event_id, NutzapStatus::Failed(e.clone()));
            }
            Err(e)
        }
    }
}

fn get_proofs_for_mint(mint_url: &str, unit: &str) -> Result<Vec<ProofData>, String> {
    let norm_unit = normalize_cashu_unit(unit);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    let mut all_proofs = Vec::new();
    for token in tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
    {
        for proof in &token.proofs {
            if proof.state == super::types::ProofState::Unspent {
                all_proofs.push(proof.clone());
            }
        }
    }
    Ok(all_proofs)
}

async fn update_local_state_after_nutzap_send(
    mint_url: &str,
    unit: &str,
    keep_proofs: &[ProofData],
    non_unspent_proofs: &[CashuProofInfoDto],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &std::collections::HashSet<String>,
) -> Result<Vec<String>, String> {
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let preserved_tokens = build_preserved_non_unspent_tokens(
        mint_url,
        unit,
        event_secrets,
        non_unspent_proofs,
        protected_secrets,
    );
    if keep_proofs.is_empty() {
        if let Err(e) =
            super::internal::replace_mint_tokens_atomically(preserved_tokens, &all_event_ids)
        {
            log::error!("Failed atomic token replace (delete): {}", e);
            if let Err(sync_err) =
                crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await
            {
                log::warn!(
                    "Failed to sync wallet state after atomic_token_replace error: {}",
                    sync_err
                );
            }
            return Err(format!("Failed to update wallet tokens: {}", e));
        }
        let empty_retained = std::collections::HashSet::new();
        let nip09_ids = safe_nip09_deletion_event_ids(
            event_secrets,
            &empty_retained,
            protected_secrets,
            true,
        );
        if !nip09_ids.is_empty()
            && let Err(e) =
                super::events::publish_token_deletion(&nip09_ids, "Nutzap exact spend").await
        {
            log::warn!(
                "Failed to publish NIP-09 deletion after exact-amount nutzap spend: {}",
                e
            );
        }
        return Ok(nip09_ids);
    }
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    let mut tokens_to_add = vec![TokenData {
        event_id: pending_event_id.clone(),
        mint: mint_url.to_string(),
        unit: unit.to_string(),
        proofs: keep_proofs.to_vec(),
        created_at: crate::platform::timestamp::now_secs(),
    }];
    tokens_to_add.extend(preserved_tokens);
    if let Err(e) = super::internal::replace_mint_tokens_atomically(tokens_to_add, &all_event_ids)
    {
        log::error!("Failed atomic token replace: {}", e);
        if let Err(sync_err) =
            crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await
        {
            log::warn!(
                "Failed to sync wallet state after atomic_token_replace error: {}",
                sync_err
            );
        }
        return Err(format!("Failed to update wallet tokens: {}", e));
    }
    super::proofs::register_proofs_in_event_map(&pending_event_id, keep_proofs);
    let retained_secrets: std::collections::HashSet<String> =
        keep_proofs.iter().map(|p| p.secret.clone()).collect();
    let del_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        true,
    );
    let real_event_id =
        match publish_change_token_event(mint_url, unit, keep_proofs, &del_ids).await {
            Ok(id) => id,
            Err(e) => {
                log::warn!(
                    "Failed to publish nutzap change token event ({}); leaving local pending placeholder",
                    e
                );
                pending_event_id.clone()
            }
        };
    let replacement_published = !real_event_id.starts_with("pending_");
    if real_event_id != pending_event_id {
        super::events::update_token_event_id(&pending_event_id, &real_event_id);
        super::proofs::register_proofs_in_event_map(&real_event_id, keep_proofs);
    }
    let nip09_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        replacement_published,
    );
    if !nip09_ids.is_empty()
        && let Err(e) = super::events::publish_token_deletion(&nip09_ids, "Nutzap change").await
    {
        log::warn!("Failed to publish NIP-09 deletion after nutzap change: {}", e);
    }
    Ok(nip09_ids)
}

async fn publish_change_token_event(
    mint_url: &str,
    unit: &str,
    proof_data: &[ProofData],
    event_ids_to_delete: &[String],
) -> Result<String, String> {
    let builder = super::events::token_event_builder(
        mint_url,
        unit,
        proof_data,
        event_ids_to_delete.to_vec(),
    )
    .await?;
    match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
        Ok(event) => {
            let pending = event.id.to_hex();
            Ok(super::events::enqueue_signed_cashu_event(
                event,
                Some(pending),
                Some(mint_url.to_string()),
            )
            .await)
        }
        Err(e) => {
            let pending_id = format!("pending_{}", uuid::Uuid::new_v4());
            log::warn!("Failed to sign change token event: {}", e);
            Ok(pending_id)
        }
    }
}

async fn publish_redeemed_token_event(
    mint_url: &str,
    unit: &str,
    proofs: &[ProofData],
) -> Result<String, String> {
    publish_change_token_event(mint_url, unit, proofs, &[]).await
}

fn redeemed_nutzaps_storage_key(pubkey_hex: &str) -> String {
    format!("nostr_blue_redeemed_nutzaps_{pubkey_hex}")
}

fn load_redeemed_nutzap_ids(pubkey_hex: &str) -> std::collections::HashSet<String> {
    let mut set: std::collections::HashSet<String> = crate::platform::storage::get::<Vec<String>>(
        &redeemed_nutzaps_storage_key(pubkey_hex),
    )
    .unwrap_or_default()
    .into_iter()
    .collect();
    let history = super::signals::WALLET_HISTORY.resolve().data().read().clone();
    for item in history {
        for redeemed_id in item.redeemed_events {
            set.insert(redeemed_id);
        }
    }
    set
}

fn record_redeemed_nutzap_id(event_id: &str) {
    let Some(pk) = auth_store::get_pubkey() else {
        return;
    };
    let key = redeemed_nutzaps_storage_key(&pk);
    let mut ids: Vec<String> = crate::platform::storage::get(&key).unwrap_or_default();
    if !ids.iter().any(|existing| existing == event_id) {
        ids.push(event_id.to_string());
        if ids.len() > 500 {
            let drain = ids.len() - 500;
            ids.drain(0..drain);
        }
        let _ = crate::platform::storage::set(&key, &ids);
    }
}

pub async fn fetch_pending_nutzaps() -> Result<usize, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(0);
    }
    let session_gen = auth_store::session_generation();
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(8),
        "cashu::fetch_pending_nutzaps",
    )
    .await;
    if !auth_store::session_current(session_gen)
        || !*nostr_client::HAS_SIGNER.peek()
        || !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
    {
        return Ok(0);
    }
    let my_info = match MY_NUTZAP_INFO.peek().clone() {
        Some(info) => info,
        None => return Ok(0),
    };
    let my_pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let already_redeemed = load_redeemed_nutzap_ids(&my_pubkey_str);
    let my_pubkey =
        PublicKey::parse(&my_pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let since = Timestamp::from(
        crate::platform::timestamp::now_secs().saturating_sub(30 * 24 * 60 * 60),
    );
    let filter = Filter::new()
        .kind(Kind::CashuNutZap)
        .pubkey(my_pubkey)
        .since(since);
    let mut targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
    for url in filter_connectable_nutzap_relays(&my_info.relays) {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        let _ = client
            .add_relay(url.clone())
            .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
            .await;
        let _ = client.connect_relay(url.clone()).await;
        targets.push((url, vec![filter.clone()]));
    }
    let target = if targets.is_empty() {
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        crate::stores::nostr_client::FetchTarget::Targeted(targets)
    };
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        target,
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch nutzaps: {}", e))?;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }
    let mut new_count = 0;
    for event in events {
        let ev_id = event.id.to_hex();
        if already_redeemed.contains(&ev_id) {
            log::debug!("Skipping already-redeemed nutzap {}", ev_id);
            continue;
        }
        match process_nutzap_event(&event).await {
            Ok(true) => new_count += 1,
            Ok(false) => {}
            Err(e) => log::warn!("Failed to process nutzap {}: {}", ev_id, e),
        }
    }
    log::info!("Fetched {} new pending nutzaps", new_count);
    Ok(new_count)
}

#[cfg(test)]
mod tests {
    use super::{is_transient_error, validate_nutzap_p2pk};
    use nostrblue_protocol::cashu_types::derive_nutzap_p2pk_pubkey_hex;

    #[test]
    fn test_transient_errors_network() {
        assert!(is_transient_error("network error"));
        assert!(is_transient_error("connection refused"));
        assert!(is_transient_error("request timeout"));
        assert!(is_transient_error("relay unavailable"));
        assert!(is_transient_error("temporary failure"));
    }

    #[test]
    fn test_transient_errors_protocol() {
        assert!(is_transient_error("http 503 service unavailable"));
        assert!(is_transient_error("websocket disconnected"));
        assert!(is_transient_error("fetch failed"));
    }

    #[test]
    fn test_permanent_errors_cdk() {
        assert!(!is_transient_error("TokenAlreadySpent"));
        assert!(!is_transient_error("token already spent"));
        assert!(!is_transient_error("InvalidProofs"));
        assert!(!is_transient_error("KeysetNotFound"));
    }

    #[test]
    fn test_permanent_errors_validation() {
        assert!(!is_transient_error("keyset expired"));
        assert!(!is_transient_error("malformed token data"));
        assert!(!is_transient_error("keyset not found variant"));
    }

    #[test]
    fn test_bare_words_default_to_transient() {
        assert!(is_transient_error("unknown route"));
        assert!(is_transient_error("Connection unknown"));
        assert!(is_transient_error("invalid state"));
        assert!(is_transient_error("invalid signature"));
        assert!(is_transient_error("unknown mint"));
        assert!(is_transient_error("keyset version mismatch"));
    }

    #[test]
    fn test_whitespace_insensitive_compound_match() {
        assert!(!is_transient_error("token already spent"));
        assert!(!is_transient_error("Token Already Spent"));
        assert!(!is_transient_error("tokenalreadyspent"));
        assert!(!is_transient_error("keyset  not   found"));
    }

    #[test]
    fn test_unknown_defaults_to_transient() {
        assert!(is_transient_error("some random error"));
        assert!(is_transient_error("unexpected failure"));
        assert!(is_transient_error("oops something went wrong"));
    }

    #[test]
    fn test_pattern_precedence() {
        assert!(is_transient_error("network returned invalid response"));
        assert!(!is_transient_error("connection expired keyset"));
    }

    #[test]
    fn validate_nutzap_p2pk_rejects_unsafe_spending_conditions() {
        let our_pk = derive_nutzap_p2pk_pubkey_hex(&"11".repeat(32)).unwrap();
        let valid_c = derive_nutzap_p2pk_pubkey_hex(&"22".repeat(32)).unwrap();
        let make_proof = |secret: &str| {
            serde_json::json!({
                "id": "00ad268c4d1f5826",
                "amount": 10,
                "secret": secret,
                "C": valid_c,
            })
            .to_string()
        };

        let ok_secret = serde_json::json!(["P2PK", { "data": our_pk, "nonce": "n1" }]).to_string();
        assert!(validate_nutzap_p2pk(&[make_proof(&ok_secret)], &our_pk).is_ok());

        let multisig = serde_json::json!(["P2PK", {
            "data": our_pk,
            "nonce": "n2",
            "tags": [["n_sigs", "2"]]
        }])
        .to_string();
        assert!(validate_nutzap_p2pk(&[make_proof(&multisig)], &our_pk).is_err());

        let sig_all = serde_json::json!(["P2PK", {
            "data": our_pk,
            "nonce": "n3",
            "tags": [["sigflag", "SIG_ALL"]]
        }])
        .to_string();
        assert!(validate_nutzap_p2pk(&[make_proof(&sig_all)], &our_pk).is_err());

        let expired_refund = serde_json::json!(["P2PK", {
            "data": our_pk,
            "nonce": "n4",
            "tags": [["locktime", "100"], ["refund", our_pk]]
        }])
        .to_string();
        assert!(validate_nutzap_p2pk(&[make_proof(&expired_refund)], &our_pk).is_err());
    }

    #[test]
    fn parse_nutzap_info_event_supports_multi_unit_mints_and_xonly_pubkey() {
        use super::parse_nutzap_info_event;
        use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
        use nostr::key::Keys;

        let author = Keys::generate();
        let author_hex = author.public_key().to_hex();
        let p2pk_keys = Keys::generate();
        let xonly_hex = p2pk_keys.public_key().to_hex();
        assert_eq!(xonly_hex.len(), 64);

        let event = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .tags(vec![
                Tag::custom("relay", ["wss://relay.example.com"]),
                Tag::custom("mint", ["https://multi.example.com/", "usd", "SAT", "eur", "sat"]),
                Tag::custom("mint", ["https://default.example.com"]),
                Tag::custom("pubkey", [xonly_hex.as_str()]),
            ])
            .finalize(&author)
            .unwrap();

        let info = parse_nutzap_info_event(&event, &author_hex)
            .expect("must accept 64-char x-only pubkey and multi-unit mint tag");
        assert_eq!(info.p2pk_pubkey, format!("02{xonly_hex}"));
        assert_eq!(info.relays, vec!["wss://relay.example.com"]);
        assert_eq!(info.mints.len(), 4);
        assert_eq!(info.mints[0].url, "https://multi.example.com/");
        assert!(crate::stores::cashu::mint_matches(
            &info.mints[0].url,
            "https://multi.example.com"
        ));
        assert_eq!(info.mints[0].unit, "usd");
        assert_eq!(info.mints[1].url, "https://multi.example.com/");
        assert_eq!(info.mints[1].unit, "sat");
        assert_eq!(info.mints[2].url, "https://multi.example.com/");
        assert_eq!(info.mints[2].unit, "eur");
        assert_eq!(info.mints[3].url, "https://default.example.com");
        assert_eq!(info.mints[3].unit, "sat");

        // Also accept uppercase hex and npub1... as `expected_pubkey`.
        use nostr::nips::nip19::ToBech32;
        assert_eq!(
            parse_nutzap_info_event(&event, &author_hex.to_ascii_uppercase())
                .expect("uppercase expected_pubkey")
                .pubkey,
            author_hex
        );
        let author_npub = author.public_key().to_bech32().unwrap();
        assert_eq!(
            parse_nutzap_info_event(&event, &author_npub)
                .expect("npub expected_pubkey")
                .pubkey,
            author_hex
        );

        // Also accept 66-char compressed pubkey (03 prefix)
        let compressed_03 = format!("03{xonly_hex}");
        let event_03 = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .tags(vec![
                Tag::custom("mint", ["https://multi.example.com", "sat"]),
                Tag::custom("pubkey", [compressed_03.as_str()]),
            ])
            .finalize(&author)
            .unwrap();
        let info_03 = parse_nutzap_info_event(&event_03, &author_hex)
            .expect("must accept 66-char compressed pubkey");
        assert_eq!(info_03.p2pk_pubkey, compressed_03);

        // Reject wrong event kind
        let wrong_kind = EventBuilder::new(Kind::TextNote, "")
            .tags(vec![
                Tag::custom("mint", ["https://multi.example.com", "sat"]),
                Tag::custom("pubkey", [xonly_hex.as_str()]),
            ])
            .finalize(&author)
            .unwrap();
        assert!(parse_nutzap_info_event(&wrong_kind, &author_hex).is_err());

        // Reject malformed pubkey
        let bad_event = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .tags(vec![
                Tag::custom("mint", ["https://multi.example.com", "sat"]),
                Tag::custom("pubkey", ["not-a-pubkey"]),
            ])
            .finalize(&author)
            .unwrap();
        assert!(parse_nutzap_info_event(&bad_event, &author_hex).is_err());
    }

    #[test]
    fn build_nutzap_info_tags_emits_64_char_xonly_pubkey_and_groups_multi_unit_mints() {
        use super::{build_nutzap_info_tags, parse_nutzap_info_event, NutzapMint};
        use nostr::event::{EventBuilder, FinalizeEvent, Kind};
        use nostr::key::Keys;

        let author = Keys::generate();
        let p2pk_sk = "11".repeat(32);
        let p2pk_compressed = derive_nutzap_p2pk_pubkey_hex(&p2pk_sk).unwrap();
        assert_eq!(p2pk_compressed.len(), 66);
        assert!(p2pk_compressed.starts_with("02"));
        let expected_xonly = &p2pk_compressed[2..];

        let mints = vec![
            NutzapMint {
                url: "https://mint-a.example.com".into(),
                unit: "sat".into(),
            },
            NutzapMint {
                url: "https://MINT-A.EXAMPLE.COM/".into(),
                unit: "USD".into(),
            },
            NutzapMint {
                url: "https://mint-b.example.com".into(),
                unit: "sat".into(),
            },
        ];
        let relays = vec![
            "wss://relay1.example.com".into(),
            "wss://relay1.example.com".into(),
        ];

        let tags = build_nutzap_info_tags(&mints, &relays, &p2pk_compressed);
        let pubkey_tag = tags
            .iter()
            .find(|t| t.kind() == "pubkey")
            .expect("pubkey tag");
        assert_eq!(pubkey_tag.content(), Some(expected_xonly));
        assert_eq!(pubkey_tag.content().unwrap().len(), 64);

        let mint_tags: Vec<&[String]> = tags
            .iter()
            .filter(|t| t.kind() == "mint")
            .map(|t| t.as_slice())
            .collect();
        assert_eq!(mint_tags.len(), 2);
        assert_eq!(
            mint_tags[0],
            &[
                "mint".to_string(),
                "https://mint-a.example.com".to_string(),
                "sat".to_string(),
                "usd".to_string()
            ][..]
        );
        assert_eq!(
            mint_tags[1],
            &[
                "mint".to_string(),
                "https://mint-b.example.com".to_string(),
                "sat".to_string()
            ][..]
        );

        let event = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .tags(tags)
            .finalize(&author)
            .unwrap();
        let roundtrip =
            parse_nutzap_info_event(&event, &author.public_key().to_hex()).expect("roundtrip");
        assert_eq!(roundtrip.p2pk_pubkey, p2pk_compressed);
        assert_eq!(roundtrip.mints.len(), 3);
        assert_eq!(roundtrip.relays, vec!["wss://relay1.example.com"]);
    }

    #[test]
    fn select_newest_nutzap_info_ignores_unverified_and_wrong_author_and_tie_breaks() {
        use super::select_newest_nutzap_info_event;
        use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        let victim = Keys::generate();
        let attacker = Keys::generate();

        let valid_older = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .custom_created_at(Timestamp::from(1_000))
            .tags(vec![
                Tag::custom("mint", ["https://mint.example", "sat"]),
                Tag::custom("pubkey", [victim.public_key().to_hex()]),
            ])
            .finalize(&victim)
            .unwrap();

        // Tampered newer event must not shadow `valid_older`.
        let mut tampered_newer = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .custom_created_at(Timestamp::from(2_000))
            .tags(vec![
                Tag::custom("mint", ["https://evil.example", "sat"]),
                Tag::custom("pubkey", [attacker.public_key().to_hex()]),
            ])
            .finalize(&victim)
            .unwrap();
        tampered_newer.content = "tampered".to_string();

        let wrong_author = EventBuilder::new(Kind::CashuNutZapInfo, "")
            .custom_created_at(Timestamp::from(3_000))
            .tags(vec![Tag::custom("mint", ["https://evil.example", "sat"])])
            .finalize(&attacker)
            .unwrap();

        let chosen = select_newest_nutzap_info_event(
            vec![tampered_newer, wrong_author, valid_older.clone()],
            victim.public_key(),
        )
        .expect("must select valid_older");
        assert_eq!(chosen.id, valid_older.id);

        // NIP-01 tie-break: same `created_at` picks lowest `id`.
        let tie_a = EventBuilder::new(Kind::CashuNutZapInfo, "a")
            .custom_created_at(Timestamp::from(5_000))
            .finalize(&victim)
            .unwrap();
        let tie_b = EventBuilder::new(Kind::CashuNutZapInfo, "b")
            .custom_created_at(Timestamp::from(5_000))
            .finalize(&victim)
            .unwrap();
        let expected_id = tie_a.id.min(tie_b.id);
        let chosen_tie =
            select_newest_nutzap_info_event(vec![tie_a, tie_b], victim.public_key()).unwrap();
        assert_eq!(chosen_tie.id, expected_id);
    }

    #[test]
    fn validate_nutzap_event_envelope_requires_kind_sig_and_recipient_p_tag() {
        use super::validate_nutzap_event_envelope;
        use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
        use nostr::key::Keys;

        let sender = Keys::generate();
        let recipient = Keys::generate();
        let other = Keys::generate();

        let valid = EventBuilder::new(Kind::CashuNutZap, "thanks")
            .tag(Tag::public_key(recipient.public_key()))
            .finalize(&sender)
            .unwrap();
        assert!(validate_nutzap_event_envelope(&valid, recipient.public_key()).is_ok());
        assert!(validate_nutzap_event_envelope(&valid, other.public_key()).is_err());

        let wrong_kind = EventBuilder::new(Kind::TextNote, "thanks")
            .tag(Tag::public_key(recipient.public_key()))
            .finalize(&sender)
            .unwrap();
        assert!(validate_nutzap_event_envelope(&wrong_kind, recipient.public_key()).is_err());

        let mut tampered = valid;
        tampered.content = "edited".to_string();
        assert!(validate_nutzap_event_envelope(&tampered, recipient.public_key()).is_err());
    }

    #[test]
    fn validate_nutzap_p2pk_accepts_valid_p2bk_and_rejects_unowned_or_malformed() {
        use super::validate_nutzap_p2pk_with_keys;
        use secp256k1::{PublicKey as SecpPublicKey, Scalar, Secp256k1, SecretKey as SecpSecretKey};
        use sha2::{Digest, Sha256};

        let secp = Secp256k1::new();
        let base_sk = SecpSecretKey::from_slice(&[0x11u8; 32]).unwrap();
        let odd_or_even_sk = base_sk.negate();
        let ephemeral_sk = SecpSecretKey::from_slice(&[0x44u8; 32]).unwrap();
        let ephemeral_pk_hex = hex::encode(SecpPublicKey::from_secret_key(&secp, &ephemeral_sk).serialize());
        let valid_c = derive_nutzap_p2pk_pubkey_hex(&"22".repeat(32)).unwrap();

        for receiver_sk in [base_sk, odd_or_even_sk] {
            let sk_hex = hex::encode(receiver_sk.secret_bytes());
            let our_pk = derive_nutzap_p2pk_pubkey_hex(&sk_hex).unwrap();
            let target_pk = SecpPublicKey::from_slice(&hex::decode(&our_pk).unwrap()).unwrap();
            let e_scalar = Scalar::from_be_bytes(ephemeral_sk.secret_bytes()).unwrap();
            let shared = target_pk.mul_tweak(&secp, &e_scalar).unwrap();
            let (z_xonly, _) = shared.x_only_public_key();
            let mut hasher = Sha256::new();
            hasher.update(b"Cashu_P2BK_v1");
            hasher.update(z_xonly.serialize());
            hasher.update([0u8]);
            let d1: [u8; 32] = hasher.clone().finalize().into();
            let r = SecpSecretKey::from_slice(&d1).unwrap_or_else(|_| {
                hasher.update([0xFF]);
                let d2: [u8; 32] = hasher.finalize().into();
                SecpSecretKey::from_slice(&d2).unwrap()
            });
            let blinded = target_pk
                .combine(&SecpPublicKey::from_secret_key(&secp, &r))
                .unwrap();
            let blinded_hex = hex::encode(blinded.serialize());

            let secret = serde_json::json!(["P2PK", { "data": blinded_hex, "nonce": "p2bk-1" }]).to_string();
            let p2bk_proof = serde_json::json!({
                "id": "00ad268c4d1f5826",
                "amount": 21,
                "secret": secret,
                "C": valid_c,
                "p2pk_e": ephemeral_pk_hex,
            })
            .to_string();

            // Valid P2BK proof accepted when our signing key is supplied.
            assert!(
                validate_nutzap_p2pk_with_keys(
                    std::slice::from_ref(&p2bk_proof),
                    &our_pk,
                    std::slice::from_ref(&sk_hex),
                )
                .is_ok()
            );

            // Wrong signing key rejected.
            let wrong_sk = "55".repeat(32);
            assert!(
                validate_nutzap_p2pk_with_keys(
                    std::slice::from_ref(&p2bk_proof),
                    &our_pk,
                    &[wrong_sk],
                )
                .is_err()
            );

            // Malformed `p2pk_e` rejected.
            let bad_e_proof = serde_json::json!({
                "id": "00ad268c4d1f5826",
                "amount": 21,
                "secret": secret,
                "C": valid_c,
                "p2pk_e": "not-a-pubkey",
            })
            .to_string();
            assert!(
                validate_nutzap_p2pk_with_keys(&[bad_e_proof], &our_pk, &[sk_hex]).is_err()
            );
        }
    }
}
