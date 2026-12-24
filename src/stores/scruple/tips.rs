//! Nostr Scruple Tips (`kind:10022` Tip Config & `kind:9322` Scruple Tip) workflows.
//!
//! Strictly obeys `nostr-sdk` 0.45 wrapper guardrails:
//! - Reads go through `nostr_client::fetch` (never raw `client.fetch_events`)
//! - Writes go through `publish_queue::enqueue_builder*` / `enqueue_to_relays_and_outbox`
//! - Recipient relay discovery uses `relay::nip65::fetch_events_from_indexers` when
//!   `kind:10022` omits explicit `relay` tags
//! - Authenticated operations gate on `HAS_SIGNER` + `USER_RELAYS_APPLIED`

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use dioxus::prelude::*;
use nostr::event::{EventBuilder, FinalizeEvent, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::{Keys, PublicKey};
use nostrblue_protocol::scruple_tips::{
    build_tip_config_tags, build_tip_tags, compute_tip_context_hash, config_signature,
    derive_context_note_secret, parse_tip_config, parse_tip_event, ScrupleMintEntry,
    ScrupleTipConfig, ScrupleTipTagParams, KIND_SCRUPLE_TIP, KIND_SCRUPLE_TIP_CONFIG,
};
use nostrblue_scruple::PK_LEN;
use rand::RngCore;

use super::init::{record_scruple_error, sync_signals_from_engines, update_scruple_prefs, SCRUPLE_ENGINES};
use super::operation_gate::acquire_operation;
use super::signals::{
    cache_tip_config, peek_tip_config, PendingScrupleTip, PendingTipStatus,
    ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use crate::stores::nostr_client::{self, FetchProfile};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::{auth_store, relay};

/// Tracks successfully claimed note commitments (`cm` hex) for the current session so
/// fabricated events claiming an occupied leaf index can never poison real tips.
static CLAIMED_COMMITMENTS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Tracks the last published `kind:10022` signature to prevent redundant republishes.
static LAST_PUBLISHED_CONFIG_SIG: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

/// Clear in-memory tip tracking caches (called at logout).
pub fn clear_tip_session_caches() {
    CLAIMED_COMMITMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *LAST_PUBLISHED_CONFIG_SIG
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// Fetch a user's replaceable `kind:10022` Scruple Tip Configuration, caching the
/// newest valid event in `SCRUPLE_TIP_CONFIG_CACHE`.
pub async fn fetch_tip_config(
    pubkey_hex: &str,
    force_refresh: bool,
) -> Result<Option<ScrupleTipConfig>, String> {
    let norm = pubkey_hex.trim().to_ascii_lowercase();
    if !force_refresh
        && let Some(cached) = peek_tip_config(&norm)
    {
        return Ok(Some(cached));
    }
    let pk = PublicKey::parse(&norm).map_err(|e| format!("Invalid pubkey '{norm}': {e}"))?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG))
        .limit(5);
    let events = nostr_client::fetch(filter, FetchProfile::Fast)
        .await
        .map_err(|e| format!("Failed to fetch kind:10022 tip config: {e}"))?;

    let newest = events
        .iter()
        .filter_map(|ev| parse_tip_config(ev).ok())
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.event_id.cmp(&a.event_id)));

    if let Some(cfg) = newest {
        cache_tip_config(cfg.clone());
        return Ok(Some(cfg));
    }
    Ok(None)
}

/// Publish (or update) the active account's replaceable `kind:10022` Scruple Tip Configuration.
pub async fn publish_my_tip_config(custom_relays: Option<Vec<String>>) -> Result<ScrupleTipConfig, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Signer not ready; sign in to publish kind:10022".to_string());
    }
    let Some(my_pk) = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase()) else {
        return Err("Not signed in".to_string());
    };

    let (active_pk, mints) = {
        let guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_ref()
            .ok_or_else(|| "Initialize your Scruple wallet before enabling Scruple Tips".to_string())?;
        let pk_hex = pair.ecash.user_lock_pubkey_hex();
        let mints: Vec<ScrupleMintEntry> = pair
            .ecash
            .balances()
            .into_iter()
            .filter_map(|b| {
                b.guardian_urls.first().map(|u| ScrupleMintEntry {
                    fed_id: b.federation_id,
                    gateway_url: u.clone(),
                })
            })
            .collect();
        (pk_hex, mints)
    };
    if mints.is_empty() {
        return Err("Join at least one Scruple federation before publishing tip config".to_string());
    }

    let prev_pks = SCRUPLE_WALLET.resolve().prefs().peek().prev_tip_pks.clone();
    let relays = match custom_relays {
        Some(list) => {
            let list_clone = list.clone();
            update_scruple_prefs(move |prefs| {
                prefs.tip_relays = list_clone;
                prefs.tips_enabled = true;
            });
            list
        }
        None => SCRUPLE_WALLET.resolve().prefs().peek().tip_relays.clone(),
    };

    let sig = config_signature(&active_pk, &prev_pks, &mints, &relays);
    let existing_same = {
        let last = LAST_PUBLISHED_CONFIG_SIG
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        last.as_deref() == Some(sig.as_str())
    };
    if existing_same
        && let Some(cached) = SCRUPLE_WALLET.resolve().my_tip_config().peek().clone()
    {
        return Ok(cached);
    }

    let tags = build_tip_config_tags(&active_pk, &prev_pks, &mints, &relays)?;
    let builder = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG), "").tags(tags);
    let event = publish_queue::enqueue_builder(builder, QueueEventType::Other("scruple".to_string()))
        .await
        .map_err(|e| format!("Failed to publish kind:10022 tip config: {e}"))?;

    let cfg = parse_tip_config(&event)?;
    *LAST_PUBLISHED_CONFIG_SIG
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(sig);
    cache_tip_config(cfg.clone());
    SCRUPLE_WALLET
        .resolve()
        .my_tip_config()
        .set(Some(cfg.clone()));
    let _ = my_pk;
    Ok(cfg)
}

/// Parameters for sending a `kind:9322` Scruple Tip.
#[derive(Clone, Debug)]
pub struct SendScrupleTipRequest {
    pub recipient_pubkey: String,
    pub amount_grains: u64,
    pub comment: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    /// When true, sign `kind:9322` with a fresh ephemeral Nostr keypair for sender privacy.
    pub anonymous: bool,
    /// Optional explicit federation override; otherwise picks a shared funded federation.
    pub federation_id: Option<String>,
}

/// Outcome of sending a `kind:9322` Scruple Tip.
#[derive(Clone, Debug)]
pub struct SendScrupleTipResult {
    pub amount_grains: u64,
}

/// Resolve delivery relays for a recipient: their `kind:10022` `relay` tags, falling back
/// to their NIP-65 `kind:10002` read relays via DISCOVERY indexers.
async fn resolve_recipient_tip_relays(config: &ScrupleTipConfig) -> Vec<String> {
    if !config.relays.is_empty() {
        return config.relays.clone();
    }
    if let Ok(pk) = PublicKey::parse(&config.nostr_pubkey)
        && let Some(client) = nostr_client::NOSTR_CLIENT.peek().clone()
        && let Ok(events) = relay::nip65::fetch_events_from_indexers(
            &client,
            Filter::new().author(pk).kind(Kind::RelayList).limit(1),
            std::time::Duration::from_secs(4),
        )
        .await
        && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
    {
        let mut read_relays = Vec::new();
        for tag in ev.tags.iter() {
            let s = tag.as_slice();
            if s.len() >= 2 && s[0] == "r" {
                let marker = s.get(2).map(String::as_str);
                if marker.is_none() || marker == Some("read") {
                    read_relays.push(s[1].clone());
                }
            }
        }
        if !read_relays.is_empty() {
            return read_relays;
        }
    }
    Vec::new()
}

/// Create a context-bound P2PK-locked SIP-0002 note and publish a `kind:9322` Scruple Tip.
pub async fn send_scruple_tip(req: SendScrupleTipRequest) -> Result<SendScrupleTipResult, String> {
    if req.amount_grains == 0 {
        return Err("Tip amount must be greater than 0 grains".to_string());
    }
    if !req.anonymous && !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to send a public Scruple tip (or toggle Anonymous)".to_string());
    }

    let recipient_hex = req.recipient_pubkey.trim().to_ascii_lowercase();
    let config = fetch_tip_config(&recipient_hex, false)
        .await?
        .ok_or_else(|| {
            "Recipient has not published a kind:10022 Scruple Tip Configuration yet".to_string()
        })?;

    let receiver_pk_bytes: [u8; PK_LEN] = hex::decode(&config.active_sqisign_pk)
        .map_err(|e| format!("Invalid recipient SQIsign pubkey: {e}"))?
        .try_into()
        .map_err(|_| "Recipient SQIsign pubkey must be 83 bytes".to_string())?;

    // Determine signing pubkey upfront so context_hash binds the exact `.pubkey` of `kind:9322`.
    let ephemeral_keys = if req.anonymous {
        Some(Keys::generate())
    } else {
        None
    };
    let sender_pubkey_hex = match &ephemeral_keys {
        Some(k) => k.public_key().to_hex(),
        None => auth_store::get_pubkey()
            .map(|s| s.to_ascii_lowercase())
            .ok_or_else(|| "Not signed in".to_string())?,
    };

    let mut salt = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt_hex = hex::encode(salt);
    let context_hash = compute_tip_context_hash(
        &sender_pubkey_hex,
        &recipient_hex,
        req.target_event_id.as_deref(),
        req.target_coordinate.as_deref(),
    )?;
    let secret = derive_context_note_secret(&context_hash, 0, &salt);

    let _op = acquire_operation("Proving STARK & sending Scruple tip…").await;
    let send_res = {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Initialize your Scruple wallet first".to_string())?;

        // Choose a shared federation listed in recipient's `kind:10022` that has sufficient balance.
        let balances = pair.ecash.balances();
        let chosen = if let Some(ref explicit_fed) = req.federation_id {
            let norm = explicit_fed.trim().to_ascii_lowercase();
            if !config.accepts_federation(&norm) {
                return Err("Selected federation is not accepted by recipient's kind:10022".to_string());
            }
            balances
                .iter()
                .find(|b| b.federation_id == norm)
                .cloned()
                .ok_or_else(|| "Selected federation is not joined in your wallet".to_string())?
        } else {
            balances
                .iter()
                .filter(|b| {
                    config.accepts_federation(&b.federation_id)
                        && req.amount_grains > b.swap_fee_grains
                        && b.unspent_grains >= req.amount_grains.saturating_add(b.swap_fee_grains)
                })
                .max_by_key(|b| b.unspent_grains)
                .cloned()
                .ok_or_else(|| {
                    "No shared funded Scruple federation matches recipient's kind:10022 mints (or amount <= swap fee)"
                        .to_string()
                })?
        };

        if req.amount_grains <= chosen.swap_fee_grains {
            return Err(format!(
                "Tip amount ({} grains) must exceed federation swap fee ({} grains)",
                req.amount_grains, chosen.swap_fee_grains
            ));
        }

        let fed_id = super::init::parse_fed_id_hex(&chosen.federation_id)?;
        let res = pair
            .ecash
            .send_p2pk(
                &fed_id,
                req.amount_grains,
                receiver_pk_bytes,
                0, // irrevocable tip
                Some(secret),
                &req.comment,
            )
            .await
            .map_err(|e| record_scruple_error(&e))?;
        sync_signals_from_engines(pair);
        res
    };

    // CRITICAL FUND SAFETY (B12): Persist the P2PK-locked `scashA...` tip token
    // locally IMMEDIATELY after federation minting and BEFORE signing/enqueuing
    // `kind:9322`, so a signing prompt dismissal, crash, or relay error never
    // loses the minted irrevocable tip token.
    let recovery_tip_id = format!("scruple_tip_{}", uuid::Uuid::new_v4());
    let recovery_key =
        auth_store::get_pubkey().map(|pk| format!("nostr_blue_unsent_scruple_tips_{pk}"));
    if let Some(ref key) = recovery_key {
        let mut saved: Vec<serde_json::Value> =
            crate::platform::storage::get(key).unwrap_or_default();
        saved.push(serde_json::json!({
            "id": recovery_tip_id,
            "recipient": recipient_hex,
            "fed_id": send_res.fed_id_hex,
            "amount_grains": req.amount_grains,
            "token": send_res.token,
            "created_at": crate::platform::timestamp::now_secs(),
        }));
        let _ = crate::platform::storage::set(key, &saved);
    }

    // Record our newly minted note commitments as federation-verified for live feed totals.
    if let Ok(decoded_tok) = nostrblue_protocol::scruple_tips::decode_scash_token_offline(&send_res.token) {
        let cms: Vec<[u8; 32]> = decoded_tok
            .notes
            .iter()
            .filter_map(|n| n.commitment(&decoded_tok.fed_id).ok())
            .collect();
        if !cms.is_empty() {
            super::signals::record_verified_tip_commitments(&cms);
        }
    }

    let gateway_hint = config.gateway_for_federation(&send_res.fed_id_hex);
    let target_relays = resolve_recipient_tip_relays(&config).await;
    let first_relay_hint = target_relays.first().map(String::as_str);

    let tags = build_tip_tags(&ScrupleTipTagParams {
        scash_token: &send_res.token,
        salt_hex: Some(&salt_hex),
        recipient_pubkey: &recipient_hex,
        fed_id: &send_res.fed_id_hex,
        gateway_url: gateway_hint,
        amount_grains: req.amount_grains,
        target_event_id: req.target_event_id.as_deref(),
        target_relay_hint: first_relay_hint,
        target_coordinate: req.target_coordinate.as_deref(),
        target_kind: req.target_kind,
    })?;
    let builder = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), req.comment).tags(tags);

    let _event = if let Some(keys) = ephemeral_keys {
        let signed = builder.finalize(&keys).map_err(|e| {
            format!(
                "Failed to sign anonymous tip event ({e}). The P2PK tip token was preserved locally so funds were not lost: {}",
                send_res.token
            )
        })?;
        publish_queue::enqueue_to_relays_and_outbox(
            signed.clone(),
            QueueEventType::Other("scruple".to_string()),
            &target_relays,
        )
        .await;
        signed
    } else {
        publish_queue::enqueue_builder_to_relays_and_outbox(
            builder,
            QueueEventType::Other("scruple".to_string()),
            &target_relays,
        )
        .await
        .map_err(|e| {
            format!(
                "Failed to publish kind:9322 Scruple tip ({e}). The P2PK tip token was preserved locally so funds were not lost: {}",
                send_res.token
            )
        })?
    };

    // Event is now safely queued for relay delivery; remove pre-sign recovery snapshot.
    if let Some(ref key) = recovery_key
        && let Ok(mut saved) = crate::platform::storage::get::<Vec<serde_json::Value>>(key)
    {
        saved.retain(|entry| entry.get("id").and_then(|v| v.as_str()) != Some(&recovery_tip_id));
        if saved.is_empty() {
            let _ = crate::platform::storage::delete(key);
        } else {
            let _ = crate::platform::storage::set(key, &saved);
        }
    }

    Ok(SendScrupleTipResult {
        amount_grains: send_res.amount_grains,
    })
}

/// Fetch incoming `kind:9322` Scruple Tips targeting the active account's pubkey & accepted
/// federations (`#p` + `#u`) and perform mandatory swap-on-receipt claiming.
pub async fn fetch_and_claim_incoming_tips() -> Result<usize, String> {
    if !*nostr_client::HAS_SIGNER.peek() || !*relay::USER_RELAYS_APPLIED.peek() {
        return Ok(0);
    }
    let Some(my_pk_hex) = auth_store::get_pubkey().map(|s| s.to_ascii_lowercase()) else {
        return Ok(0);
    };
    let Ok(my_pk) = PublicKey::parse(&my_pk_hex) else {
        return Ok(0);
    };

    let (my_sqisign_pk, accepted_feds) = {
        let guard = SCRUPLE_ENGINES.lock().await;
        let Some(pair) = guard.as_ref() else {
            return Ok(0);
        };
        let pk = pair.ecash.user_lock_pubkey_hex();
        let feds: Vec<String> = pair
            .ecash
            .balances()
            .into_iter()
            .map(|b| b.federation_id)
            .collect();
        (pk, feds)
    };
    if accepted_feds.is_empty() {
        return Ok(0);
    }

    let u_tag = SingleLetterTag::from_char('u').expect("valid single-letter tag");
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .pubkey(my_pk)
        .custom_tags(u_tag, accepted_feds.clone())
        .limit(100);

    let events = nostr_client::fetch(filter, FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch incoming Scruple tips: {e}"))?;

    let mut to_claim: Vec<PendingScrupleTip> = Vec::new();
    for ev in &events {
        let Ok(parsed) = parse_tip_event(ev) else {
            continue;
        };
        if parsed.recipient_pubkey != my_pk_hex {
            continue;
        }
        if !accepted_feds.iter().any(|f| f == &parsed.fed_id) {
            continue;
        }
        // Only auto-claim notes locked to our active SQIsign key.
        let locked_to_me = parsed.token.notes.iter().all(|n| {
            n.p2pk_lock
                .as_ref()
                .is_some_and(|l| l.receiver_pk_hex() == my_sqisign_pk)
        });
        if !locked_to_me {
            continue;
        }
        // Compute first note commitment `cm` for deduplication (Appendix F: never mark failed leaf_index).
        let Some(first_cm) = parsed
            .token
            .notes
            .first()
            .and_then(|n| n.commitment(&parsed.token.fed_id).ok())
        else {
            continue;
        };
        let cm_hex = hex::encode(first_cm);
        if CLAIMED_COMMITMENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&cm_hex)
        {
            continue;
        }
        to_claim.push(PendingScrupleTip {
            event_id: parsed.event_id,
            sender_pubkey: parsed.sender_pubkey,
            fed_id: parsed.fed_id,
            amount_grains: parsed.total_grains,
            comment: parsed.comment,
            raw_token: parsed.raw_token,
            commitment_hex: cm_hex,
            target_event_id: parsed.target_event_id,
            created_at: parsed.created_at,
            status: PendingTipStatus::Pending,
        });
    }

    if to_claim.is_empty() {
        return Ok(0);
    }

    let auto_claim = SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim;
    let mut claimed_count = 0usize;
    let mut updated_pending = SCRUPLE_WALLET.resolve().pending_tips().peek().clone();

    for mut tip in to_claim {
        if updated_pending
            .iter()
            .any(|p| p.commitment_hex == tip.commitment_hex && p.status == PendingTipStatus::Claimed)
        {
            continue;
        }
        if !auto_claim {
            if !updated_pending.iter().any(|p| p.event_id == tip.event_id) {
                updated_pending.push(tip);
            }
            continue;
        }

        tip.status = PendingTipStatus::Claiming;
        let _op = acquire_operation("Claiming incoming Scruple tip…").await;
        let claim_res = {
            let mut guard = SCRUPLE_ENGINES.lock().await;
            match guard.as_mut() {
                Some(pair) => {
                    let r = pair.ecash.receive_token(&tip.raw_token).await;
                    if r.is_ok() {
                        sync_signals_from_engines(pair);
                    }
                    r
                }
                None => Err(nostrblue_scruple::ScrupleError::InvalidArgument(
                    "Scruple wallet not initialized".into(),
                )),
            }
        };

        match claim_res {
            Ok(_) => {
                if let Ok(decoded_tok) =
                    nostrblue_protocol::scruple_tips::decode_scash_token_offline(&tip.raw_token)
                {
                    let cms: Vec<[u8; 32]> = decoded_tok
                        .notes
                        .iter()
                        .filter_map(|n| n.commitment(&decoded_tok.fed_id).ok())
                        .collect();
                    if !cms.is_empty() {
                        super::signals::record_verified_tip_commitments(&cms);
                    }
                }
                CLAIMED_COMMITMENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(tip.commitment_hex.clone());
                tip.status = PendingTipStatus::Claimed;
                claimed_count += 1;
            }
            Err(e) => {
                let msg = e.to_string();
                let lower = msg.to_ascii_lowercase();
                // Already spent/claimed on another device -> mark claimed locally so we stop retrying.
                if lower.contains("already spent")
                    || lower.contains("nullifier")
                    || lower.contains("code 1003")
                {
                    CLAIMED_COMMITMENTS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(tip.commitment_hex.clone());
                    tip.status = PendingTipStatus::Claimed;
                } else {
                    tip.status = PendingTipStatus::Failed(msg);
                }
            }
        }
        updated_pending.retain(|p| p.event_id != tip.event_id);
        updated_pending.push(tip);
    }

    updated_pending.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    updated_pending.truncate(100);
    SCRUPLE_WALLET.resolve().pending_tips().set(updated_pending);
    Ok(claimed_count)
}
